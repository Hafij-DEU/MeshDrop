//! Internet reach (M5c), a port of `packages/core/src/reach/*.ts`. Desktop only: Android has none.
//!
//! - `fetch`: one HTTP or HTTPS request (UPnP gateways, DuckDNS, public-address checks, ACME).
//! - NAT: UPnP IGD (SSDP + SOAP) and NAT-PMP (RFC 6886) on the owner's router.
//! - `detect`: which internet mode can work here (CGNAT or not).
//! - `duckdns_update`: the free dynamic name and the DNS-01 TXT record.
//! - `obtain_certificate`: a minimal ACME (RFC 8555) client, DNS-01 through DuckDNS.
//! - Tunnels: Tailscale Funnel and a Cloudflare named tunnel, driven through their installed CLIs.
//! - `ReachManager`: one mode at a time, chosen by the owner, kept in `<home>/reach/`.

use crate::guest::{Body, Req, Resp};
use crate::sender::BoxFut;
use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde_json::{json, Map, Value};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---- one HTTP request -------------------------------------------------------------------------

pub struct WebResponse {
    pub status: u16,
    pub headers: hyper::HeaderMap,
    pub body: Bytes,
}

impl WebResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
    }
    pub fn json(&self) -> Result<Value> {
        Ok(serde_json::from_slice(&self.body)?)
    }
}

const MAX_BODY: usize = 4 * 1024 * 1024;

/// One request to an http:// or https:// URL (CA-checked), no redirects, the whole answer read.
pub async fn fetch(method: &str, url: &str, headers: &[(&str, &str)], body: Option<Bytes>, timeout: Duration) -> Result<WebResponse> {
    tokio::time::timeout(timeout, fetch_inner(method, url, headers, body)).await.map_err(|_| anyhow!("timed out"))?
}

async fn fetch_inner(method: &str, url: &str, headers: &[(&str, &str)], body: Option<Bytes>) -> Result<WebResponse> {
    let u = url::Url::parse(url)?;
    let host = u.host_str().ok_or_else(|| anyhow!("no host"))?.to_string();
    let port = u.port_or_known_default().ok_or_else(|| anyhow!("no port"))?;
    let connect_host = host.trim_start_matches('[').trim_end_matches(']').to_string();
    let tcp = tokio::net::TcpStream::connect((connect_host.as_str(), port)).await?;
    let path = match u.query() {
        Some(q) => format!("{}?{q}", u.path()),
        None => u.path().to_string(),
    };
    let host_header = match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.clone(),
    };
    let mut req = hyper::Request::builder().method(method).uri(path).header("host", host_header).header("user-agent", "MeshDrop").header("accept", "*/*");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let req = req.body(Full::new(body.unwrap_or_default()))?;
    let res = match u.scheme() {
        "https" => {
            let name = rustls::pki_types::ServerName::try_from(connect_host.clone())?;
            let tls = tokio_rustls::TlsConnector::from(crate::tls::web_client_config()?).connect(name, tcp).await?;
            let (mut s, conn) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(tls)).await?;
            tokio::spawn(conn);
            s.send_request(req).await?
        }
        "http" => {
            let (mut s, conn) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(tcp)).await?;
            tokio::spawn(conn);
            s.send_request(req).await?
        }
        other => bail!("unsupported scheme {other}"),
    };
    let status = res.status().as_u16();
    let headers = res.headers().clone();
    let mut b = res.into_body();
    let mut out = Vec::new();
    while let Some(fr) = b.frame().await {
        if let Ok(c) = fr?.into_data() {
            if out.len() + c.len() > MAX_BODY {
                bail!("answer too large");
            }
            out.extend_from_slice(&c);
        }
    }
    Ok(WebResponse { status, headers, body: Bytes::from(out) })
}

/// URLSearchParams encoding of one value.
pub fn form(s: &str) -> String {
    s.bytes().map(|c| if c.is_ascii_alphanumeric() || b"*-._".contains(&c) { (c as char).to_string() } else if c == b' ' { "+".into() } else { format!("%{c:02X}") }).collect()
}

fn query(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{}={}", form(k), form(v))).collect::<Vec<_>>().join("&")
}

fn now_ms() -> i64 {
    crate::guest::now_ms() as i64
}

// ---- UPnP IGD ---------------------------------------------------------------------------------

const IGD_TYPES: [&str; 2] = ["urn:schemas-upnp-org:device:InternetGatewayDevice:1", "urn:schemas-upnp-org:device:InternetGatewayDevice:2"];

#[derive(Debug, Clone, PartialEq)]
pub struct Igd {
    pub control: String,
    pub service: String,
}

impl Igd {
    pub fn to_json(&self) -> Value {
        json!({ "control": self.control, "service": self.service })
    }
}

#[derive(Debug, Clone, Default)]
pub struct SsdpOptions {
    pub address: Option<String>,
    pub port: Option<u16>,
    pub timeout_ms: Option<u64>,
}

/// SSDP M-SEARCH for an Internet Gateway Device; its description URL (LOCATION).
pub async fn ssdp_discover(o: &SsdpOptions) -> Result<String> {
    let address = o.address.clone().unwrap_or_else(|| "239.255.255.250".into());
    let port = o.port.unwrap_or(1900);
    let s = tokio::net::UdpSocket::bind("0.0.0.0:0").await?;
    for st in IGD_TYPES {
        let req = format!("M-SEARCH * HTTP/1.1\r\nHOST: {address}:{port}\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {st}\r\n\r\n");
        let _ = s.send_to(req.as_bytes(), (address.as_str(), port)).await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(o.timeout_ms.unwrap_or(3000));
    let mut buf = vec![0u8; 8192];
    loop {
        let n = match tokio::time::timeout_at(deadline, s.recv_from(&mut buf)).await {
            Err(_) => bail!("no UPnP gateway answered"),
            Ok(Err(e)) => match e.kind() {
                // an ICMP "port unreachable" from a previous send: keep listening
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset => continue,
                _ => return Err(e.into()),
            },
            Ok(Ok((n, _))) => n,
        };
        let msg: String = buf[..n].iter().map(|&b| b as char).collect(); // latin1
        for line in msg.split('\n') {
            let l = line.trim_end_matches('\r');
            if l.len() > 9 && l[..9].eq_ignore_ascii_case("location:") {
                let v = l[9..].trim_start();
                let v: String = v.chars().take_while(|c| !c.is_whitespace()).collect();
                if v.len() >= 7 && v[..7].eq_ignore_ascii_case("http://") {
                    return Ok(v);
                }
                break;
            }
        }
    }
}

/// `<(?:\w+:)?name>([^<]*)</(?:\w+:)?name>`, case-insensitive, first match, trimmed.
pub fn tag(xml: &str, name: &str) -> Option<String> {
    let lower = xml.to_ascii_lowercase();
    let name = name.to_ascii_lowercase();
    let b = lower.as_bytes();
    let word = |i: usize| -> usize {
        let mut j = i;
        while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
            j += 1;
        }
        j
    };
    // after "<" or "</": an optional "\w+:" then the name and ">"; returns the index past ">"
    let open = |mut i: usize| -> Option<usize> {
        let w = word(i);
        if w > i && b.get(w) == Some(&b':') && lower[w + 1..].starts_with(&name) && b.get(w + 1 + name.len()) == Some(&b'>') {
            return Some(w + 1 + name.len() + 1);
        }
        if lower[i..].starts_with(&name) && b.get(i + name.len()) == Some(&b'>') {
            i += name.len() + 1;
            return Some(i);
        }
        None
    };
    let mut i = 0;
    while let Some(p) = lower[i..].find('<') {
        let at = i + p;
        i = at + 1;
        let Some(start) = open(at + 1) else { continue };
        let end = lower[start..].find('<').map(|e| start + e)?;
        if b.get(end + 1) == Some(&b'/') && open(end + 2).is_some() {
            return Some(xml[start..end].trim().to_string());
        }
    }
    None
}

fn wan_service(t: &str) -> bool {
    // /urn:schemas-upnp-org:service:WAN(IP|PPP)Connection:\d/
    let pre = "urn:schemas-upnp-org:service:WAN";
    let mut from = 0;
    while let Some(p) = t[from..].find(pre) {
        let rest = &t[from + p + pre.len()..];
        for mid in ["IPConnection:", "PPPConnection:"] {
            if rest.starts_with(mid) && rest[mid.len()..].starts_with(|c: char| c.is_ascii_digit()) {
                return true;
            }
        }
        from += p + 1;
    }
    false
}

/// Reads the device description and finds the WAN connection service's control URL.
pub async fn igd_from_location(location: &str) -> Result<Igd> {
    let r = fetch("GET", location, &[], None, Duration::from_secs(5)).await?;
    if !r.ok() {
        bail!("gateway description: HTTP {}", r.status);
    }
    let xml = r.text();
    let xml: String = xml.chars().take(1_000_000).collect();
    let lower = xml.to_ascii_lowercase();
    let starts: Vec<usize> = lower.match_indices("<service>").map(|(i, _)| i + "<service>".len()).collect();
    for (k, &s) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map(|n| n - "<service>".len()).unwrap_or(xml.len());
        let svc = &xml[s..end];
        if let (Some(ty), Some(ctl)) = (tag(svc, "serviceType"), tag(svc, "controlURL")) {
            if wan_service(&ty) {
                let base = tag(&xml, "URLBase").filter(|b| !b.is_empty()).unwrap_or_else(|| location.to_string());
                return Ok(Igd { service: ty, control: url::Url::parse(&base)?.join(&ctl)?.to_string() });
            }
        }
    }
    bail!("the gateway has no WAN connection service")
}

fn xml_escape(s: &str) -> String {
    s.chars().map(|c| if "<>&'\"".contains(c) { format!("&#{};", c as u32) } else { c.to_string() }).collect()
}

async fn soap(igd: &Igd, action: &str, args: &[(&str, String)]) -> Result<String> {
    let inner: String = args.iter().map(|(k, v)| format!("<{k}>{}</{k}>", xml_escape(v))).collect();
    let body = format!(
        "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{}\">{inner}</u:{action}></s:Body></s:Envelope>",
        igd.service
    );
    let sa = format!("\"{}#{action}\"", igd.service);
    let r = fetch("POST", &igd.control, &[("content-type", "text/xml; charset=\"utf-8\""), ("soapaction", &sa)], Some(Bytes::from(body)), Duration::from_secs(5)).await?;
    let text: String = r.text().chars().take(1_000_000).collect();
    if !r.ok() {
        bail!("UPnP {action} refused: {}", tag(&text, "errorDescription").unwrap_or_else(|| format!("HTTP {}", r.status)));
    }
    Ok(text)
}

pub async fn upnp_external_ip(igd: &Igd) -> Result<String> {
    tag(&soap(igd, "GetExternalIPAddress", &[]).await?, "NewExternalIPAddress").filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("the gateway did not say its external address"))
}

pub struct Mapping<'a> {
    pub external_port: u16,
    pub internal_port: u16,
    pub internal_client: &'a str,
    pub description: &'a str,
    pub lease_sec: u32,
}

pub async fn upnp_map(igd: &Igd, m: &Mapping<'_>) -> Result<()> {
    soap(
        igd,
        "AddPortMapping",
        &[
            ("NewRemoteHost", String::new()),
            ("NewExternalPort", m.external_port.to_string()),
            ("NewProtocol", "TCP".into()),
            ("NewInternalPort", m.internal_port.to_string()),
            ("NewInternalClient", m.internal_client.into()),
            ("NewEnabled", "1".into()),
            ("NewPortMappingDescription", m.description.into()),
            ("NewLeaseDuration", m.lease_sec.to_string()),
        ],
    )
    .await?;
    Ok(())
}

pub async fn upnp_unmap(igd: &Igd, external_port: u16) -> Result<()> {
    soap(igd, "DeletePortMapping", &[("NewRemoteHost", String::new()), ("NewExternalPort", external_port.to_string()), ("NewProtocol", "TCP".into())]).await?;
    Ok(())
}

/// The local address this host uses to reach `host` (what the router should forward to).
pub fn local_address_for(host: &str) -> Result<String> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0")?;
    s.connect((host, 9))?;
    Ok(s.local_addr()?.ip().to_string())
}

// ---- NAT-PMP ----------------------------------------------------------------------------------

/// The IPv4 default gateway from /proc/net/route (Linux), or None.
pub fn default_gateway(route_file: Option<&Path>) -> Option<String> {
    let text = std::fs::read_to_string(route_file.unwrap_or(Path::new("/proc/net/route"))).ok()?;
    for line in text.split('\n').skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.get(1) == Some(&"00000000") && f.get(2).is_some_and(|g| !g.is_empty() && *g != "00000000") {
            // parseInt(hex, 16): the leading hex digits
            let digits: String = f[2].chars().take_while(char::is_ascii_hexdigit).collect();
            let n = u64::from_str_radix(&digits, 16).ok()? as u32;
            return Some(format!("{}.{}.{}.{}", n & 255, (n >> 8) & 255, (n >> 16) & 255, n >> 24));
        }
    }
    None
}

async fn pmp(gateway: &str, req: &[u8], op: u8, port: u16, timeout_ms: u64) -> Result<Vec<u8>> {
    let s = tokio::net::UdpSocket::bind("0.0.0.0:0").await?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut wait = 250u64;
    let mut buf = vec![0u8; 1500];
    loop {
        if Instant::now() > deadline {
            bail!("no NAT-PMP answer from the gateway");
        }
        let _ = s.send_to(req, (gateway, port)).await;
        let until = tokio::time::Instant::now() + Duration::from_millis(wait);
        wait *= 2;
        loop {
            match tokio::time::timeout_at(until, s.recv_from(&mut buf)).await {
                Err(_) => break,
                Ok(Err(_)) => continue,
                Ok(Ok((n, _))) => {
                    let b = &buf[..n];
                    if b.len() < 8 || b[0] != 0 || b[1] != op {
                        continue;
                    }
                    let result = u16::from_be_bytes([b[2], b[3]]);
                    if result != 0 {
                        bail!("NAT-PMP refused (result {result})");
                    }
                    return Ok(b.to_vec());
                }
            }
        }
    }
}

pub async fn pmp_external_ip(gateway: &str, port: Option<u16>, timeout_ms: Option<u64>) -> Result<String> {
    let b = pmp(gateway, &[0, 0], 128, port.unwrap_or(5351), timeout_ms.unwrap_or(2000)).await?;
    if b.len() < 12 {
        bail!("short NAT-PMP answer");
    }
    Ok(format!("{}.{}.{}.{}", b[8], b[9], b[10], b[11]))
}

/// Maps TCP `internal_port` to `external_port` for `lifetime_sec` (0 removes it); the port granted.
pub async fn pmp_map(gateway: &str, internal_port: u16, external_port: u16, lifetime_sec: u32, port: Option<u16>, timeout_ms: Option<u64>) -> Result<u16> {
    let mut req = vec![0u8; 12];
    req[1] = 2;
    req[4..6].copy_from_slice(&internal_port.to_be_bytes());
    req[6..8].copy_from_slice(&external_port.to_be_bytes());
    req[8..12].copy_from_slice(&lifetime_sec.to_be_bytes());
    let b = pmp(gateway, &req, 130, port.unwrap_or(5351), timeout_ms.unwrap_or(2000)).await?;
    if b.len() < 16 {
        bail!("short NAT-PMP answer");
    }
    Ok(u16::from_be_bytes([b[10], b[11]]))
}

// ---- detection --------------------------------------------------------------------------------

const DEFAULT_PUBLIC_IP_URLS: [&str; 2] = ["https://api.ipify.org", "https://ifconfig.me/ip"];

fn ipv4_parts(ip: &str) -> Option<[u32; 4]> {
    let p: Vec<&str> = ip.split('.').collect();
    if p.len() != 4 || p.iter().any(|x| x.is_empty() || x.len() > 3 || !x.bytes().all(|c| c.is_ascii_digit())) {
        return None;
    }
    Some([p[0].parse().ok()?, p[1].parse().ok()?, p[2].parse().ok()?, p[3].parse().ok()?])
}

/// Private, carrier-grade NAT or loopback IPv4 ranges.
pub fn is_shared(ip: &str) -> bool {
    let Some([a, b, ..]) = ipv4_parts(ip) else { return false };
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168) || (a == 100 && (64..=127).contains(&b)) || a == 127
}

#[derive(Debug, Clone, Default)]
pub struct DetectOptions {
    pub public_ip_urls: Option<Vec<String>>,
    pub ssdp: SsdpOptions,
    /// None: read the route table; Some(None): no gateway.
    pub gateway: Option<Option<String>>,
    pub natpmp_port: Option<u16>,
}

impl DetectOptions {
    fn gateway(&self) -> Option<String> {
        match &self.gateway {
            None => default_gateway(None),
            Some(g) => g.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Detection {
    pub wan_ip: Option<String>,
    pub public_ip: Option<String>,
    pub upnp: bool,
    pub natpmp: bool,
    pub cgnat: bool,
    pub suggestion: &'static str,
    pub reason: String,
    pub igd: Option<Igd>,
}

impl Detection {
    /// Without the gateway's control URL (what the UI sees).
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        if let Some(w) = &self.wan_ip {
            m.insert("wanIp".into(), json!(w));
        }
        if let Some(p) = &self.public_ip {
            m.insert("publicIp".into(), json!(p));
        }
        m.insert("upnp".into(), json!(self.upnp));
        m.insert("natpmp".into(), json!(self.natpmp));
        m.insert("cgnat".into(), json!(self.cgnat));
        m.insert("suggestion".into(), json!(self.suggestion));
        m.insert("reason".into(), json!(self.reason));
        Value::Object(m)
    }
}

pub async fn public_ip(urls: Option<&[String]>) -> Option<String> {
    let defaults: Vec<String> = DEFAULT_PUBLIC_IP_URLS.iter().map(|s| s.to_string()).collect();
    for u in urls.unwrap_or(&defaults) {
        if let Ok(r) = fetch("GET", u, &[], None, Duration::from_secs(5)).await {
            let t = r.text().trim().to_string();
            if r.ok() && ipv4_parts(&t).is_some() {
                return Some(t);
            }
        }
    }
    None
}

pub async fn detect(o: &DetectOptions) -> Detection {
    let mut wan_ip = None;
    let mut igd = None;
    let mut upnp = false;
    let mut natpmp = false;
    let ssdp = SsdpOptions { timeout_ms: Some(o.ssdp.timeout_ms.unwrap_or(2500)), ..o.ssdp.clone() };
    if let Ok(loc) = ssdp_discover(&ssdp).await {
        if let Ok(g) = igd_from_location(&loc).await {
            igd = Some(g.clone());
            if let Ok(ip) = upnp_external_ip(&g).await {
                wan_ip = Some(ip);
                upnp = true;
            }
        }
    }
    if wan_ip.is_none() {
        if let Some(gw) = o.gateway() {
            if let Ok(ip) = pmp_external_ip(&gw, o.natpmp_port, None).await {
                wan_ip = Some(ip);
                natpmp = true;
            }
        }
    }
    let public = public_ip(o.public_ip_urls.as_deref()).await;
    let cgnat = wan_ip.as_deref().is_some_and(is_shared) || (wan_ip.is_some() && public.is_some() && wan_ip != public);
    let pub_part = public.as_ref().map(|p| format!(" ({p})")).unwrap_or_default();
    let (suggestion, reason) = if cgnat {
        ("tunnel", format!("Your router's internet address ({}) is not your public address{pub_part}: your provider shares it (CGNAT), so port forwarding cannot work. Use a tunnel.", wan_ip.as_deref().unwrap_or("")))
    } else if upnp || natpmp {
        ("port-forward", format!("Your router can open a port automatically ({}) and has a public address{pub_part}: port forwarding can work. A tunnel works too.", if upnp { "UPnP" } else { "NAT-PMP" }))
    } else {
        ("tunnel", "Your router does not open ports automatically. A tunnel is simplest; port forwarding needs a manual rule on the router.".to_string())
    };
    Detection { wan_ip, public_ip: public, upnp, natpmp, cgnat, suggestion, reason, igd }
}

// ---- DuckDNS ----------------------------------------------------------------------------------

pub const DUCKDNS_URL: &str = "https://www.duckdns.org";

#[derive(Debug, Clone, Default)]
pub struct DuckUpdate {
    pub domain: String,
    pub token: String,
    pub ip: Option<String>,
    pub txt: Option<String>,
    pub clear_txt: bool,
    pub base_url: Option<String>,
}

fn duck_name(domain: &str) -> String {
    let d = if domain.len() >= 12 && domain[domain.len() - 12..].eq_ignore_ascii_case(".duckdns.org") { &domain[..domain.len() - 12] } else { domain };
    d.to_lowercase()
}

fn duck_name_ok(d: &str) -> bool {
    (1..=63).contains(&d.len()) && d.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// Sets the address (empty: the caller's) and/or the TXT record. The token is never put in errors.
pub async fn duckdns_update(o: &DuckUpdate) -> Result<()> {
    let domain = duck_name(&o.domain);
    if !duck_name_ok(&domain) {
        bail!("invalid DuckDNS name");
    }
    let mut q: Vec<(&str, &str)> = vec![("domains", &domain), ("token", &o.token), ("ip", o.ip.as_deref().unwrap_or(""))];
    if let Some(t) = &o.txt {
        q.push(("txt", t));
    }
    if o.clear_txt {
        q.push(("clear", "true"));
    }
    let url = format!("{}/update?{}", o.base_url.as_deref().unwrap_or(DUCKDNS_URL), query(&q));
    let body = match fetch("GET", &url, &[], None, Duration::from_secs(10)).await {
        Ok(r) => r.text().trim().to_string(),
        Err(_) => bail!("DuckDNS did not answer"),
    };
    if !body.starts_with("OK") {
        bail!("DuckDNS refused the update (check the name and token)");
    }
    Ok(())
}

// ---- ACME -------------------------------------------------------------------------------------

pub const LETS_ENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";
const LETS_ENCRYPT_STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";

fn b64u(b: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(b)
}

/// PEM blocks of `label` in `text`, decoded.
pub fn pem_blocks(text: &str, label: &str) -> Vec<Vec<u8>> {
    let (begin, end) = (format!("-----BEGIN {label}-----"), format!("-----END {label}-----"));
    let mut out = vec![];
    let mut rest = text;
    while let Some(b) = rest.find(&begin) {
        let after = &rest[b + begin.len()..];
        let Some(e) = after.find(&end) else { break };
        let b64: String = after[..e].chars().filter(|c| !c.is_whitespace()).collect();
        if let Ok(d) = STANDARD.decode(b64) {
            out.push(d);
        }
        rest = &after[e + end.len()..];
    }
    out
}

pub fn to_pem(label: &str, der: &[u8]) -> String {
    let b = STANDARD.encode(der);
    let lines: Vec<&str> = b.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).unwrap()).collect();
    format!("-----BEGIN {label}-----\n{}\n-----END {label}-----\n", lines.join("\n"))
}

/// An ES256 account key (PKCS#8).
pub struct AccountKey {
    pkcs8: Vec<u8>,
    key: EcdsaKeyPair,
}

impl AccountKey {
    pub fn generate() -> Result<AccountKey> {
        let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new()).map_err(|_| anyhow!("key generation failed"))?;
        AccountKey::from_pkcs8(doc.as_ref())
    }
    pub fn from_pkcs8(der: &[u8]) -> Result<AccountKey> {
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der, &SystemRandom::new()).map_err(|_| anyhow!("not a P-256 key"))?;
        Ok(AccountKey { pkcs8: der.to_vec(), key })
    }
    pub fn pem(&self) -> String {
        to_pem("PRIVATE KEY", &self.pkcs8)
    }
    fn jwk(&self) -> (String, String) {
        let p = self.key.public_key().as_ref();
        (b64u(&p[1..33]), b64u(&p[33..65]))
    }
    fn jwk_json(&self) -> Value {
        let (x, y) = self.jwk();
        json!({ "crv": "P-256", "kty": "EC", "x": x, "y": y })
    }
    /// RFC 7638 thumbprint: SHA-256 of the required members in lexicographic order.
    pub fn thumbprint(&self) -> String {
        let (x, y) = self.jwk();
        b64u(ring::digest::digest(&ring::digest::SHA256, format!("{{\"crv\":\"P-256\",\"kty\":\"EC\",\"x\":\"{x}\",\"y\":\"{y}\"}}").as_bytes()).as_ref())
    }
}

pub type TxtFn = Box<dyn Fn(String) -> BoxFut<'static, Result<()>> + Send + Sync>;

pub struct ObtainOptions {
    pub directory_url: String,
    pub account_key: AccountKey,
    pub domain: String,
    pub email: Option<String>,
    /// Publishes the DNS-01 TXT value at _acme-challenge.<domain> (DuckDNS: its TXT update).
    pub set_txt: TxtFn,
    pub clear_txt: Option<Box<dyn Fn() -> BoxFut<'static, Result<()>> + Send + Sync>>,
    /// Time for the TXT record to be visible before the CA looks (default 30 s).
    pub propagation_ms: Option<u64>,
    pub poll_ms: Option<u64>,
}

struct Acme<'a> {
    o: &'a ObtainOptions,
    nonce: String,
    kid: Option<String>,
}

const ACME_TIMEOUT: Duration = Duration::from_secs(30);

impl Acme<'_> {
    async fn post(&mut self, url: &str, payload: Option<&Value>) -> Result<WebResponse> {
        let mut retry = true;
        loop {
            let mut h = Map::new();
            h.insert("alg".into(), json!("ES256"));
            h.insert("nonce".into(), json!(self.nonce));
            h.insert("url".into(), json!(url));
            match &self.kid {
                Some(k) => h.insert("kid".into(), json!(k)),
                None => h.insert("jwk".into(), self.o.account_key.jwk_json()),
            };
            let p = b64u(Value::Object(h).to_string().as_bytes());
            let pl = payload.map(|v| b64u(v.to_string().as_bytes())).unwrap_or_default();
            let sig = self.o.account_key.key.sign(&SystemRandom::new(), format!("{p}.{pl}").as_bytes()).map_err(|_| anyhow!("signing failed"))?;
            let body = json!({ "protected": p, "payload": pl, "signature": b64u(sig.as_ref()) }).to_string();
            let r = fetch("POST", url, &[("content-type", "application/jose+json")], Some(Bytes::from(body)), ACME_TIMEOUT).await?;
            if let Some(n) = r.header("replay-nonce") {
                self.nonce = n;
            }
            if !r.ok() {
                let err = r.json().unwrap_or(json!({}));
                if retry && err.get("type").and_then(Value::as_str) == Some("urn:ietf:params:acme:error:badNonce") {
                    retry = false;
                    continue;
                }
                let path = url::Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default();
                let detail = err.get("detail").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| r.status.to_string());
                bail!("ACME {path}: {detail}");
            }
            return Ok(r);
        }
    }
}

/// Gets a certificate for `domain` over DNS-01; (certificate chain PEM, its key's PKCS#8 PEM).
pub async fn obtain_certificate(o: &ObtainOptions) -> Result<(String, String)> {
    let poll = Duration::from_millis(o.poll_ms.unwrap_or(2000));
    let dir = fetch("GET", &o.directory_url, &[], None, ACME_TIMEOUT).await?.json()?;
    let get = |k: &str| dir.get(k).and_then(Value::as_str).map(str::to_string).ok_or_else(|| anyhow!("ACME directory without {k}"));
    let (new_nonce, new_account, new_order) = (get("newNonce")?, get("newAccount")?, get("newOrder")?);
    let nonce = fetch("HEAD", &new_nonce, &[], None, ACME_TIMEOUT).await?.header("replay-nonce").unwrap_or_default();
    let mut a = Acme { o, nonce, kid: None };
    let mut acct = json!({ "termsOfServiceAgreed": true });
    if let Some(e) = &o.email {
        acct["contact"] = json!([format!("mailto:{e}")]);
    }
    let r = a.post(&new_account, Some(&acct)).await?;
    a.kid = Some(r.header("location").ok_or_else(|| anyhow!("ACME account has no location"))?);
    let r = a.post(&new_order, Some(&json!({ "identifiers": [{ "type": "dns", "value": o.domain }] }))).await?;
    let order_url = r.header("location").unwrap_or_default();
    let mut order = r.json()?;
    let result = async {
        let authz: Vec<String> = order.get("authorizations").and_then(Value::as_array).map(|v| v.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
        for az in authz {
            let st = a.post(&az, None).await?.json()?;
            if st.get("status").and_then(Value::as_str) == Some("valid") {
                continue;
            }
            let ch = st.get("challenges").and_then(Value::as_array).and_then(|c| c.iter().find(|c| c.get("type").and_then(Value::as_str) == Some("dns-01")).cloned()).ok_or_else(|| anyhow!("the CA offered no DNS-01 challenge"))?;
            let token = ch.get("token").and_then(Value::as_str).unwrap_or_default();
            let url = ch.get("url").and_then(Value::as_str).unwrap_or_default().to_string();
            let txt = b64u(ring::digest::digest(&ring::digest::SHA256, format!("{token}.{}", o.account_key.thumbprint()).as_bytes()).as_ref());
            (o.set_txt)(txt).await?;
            tokio::time::sleep(Duration::from_millis(o.propagation_ms.unwrap_or(30_000))).await;
            a.post(&url, Some(&json!({}))).await?;
            let mut i = 0;
            loop {
                let s = a.post(&az, None).await?.json()?;
                let status = s.get("status").and_then(Value::as_str).unwrap_or_default().to_string();
                if status == "valid" {
                    break;
                }
                if status == "invalid" || i > 60 {
                    let detail = s.get("challenges").and_then(Value::as_array).and_then(|c| c.iter().find_map(|c| c.get("error")?.get("detail")?.as_str().map(str::to_string)));
                    bail!("DNS check failed: {}", detail.unwrap_or(status));
                }
                i += 1;
                tokio::time::sleep(poll).await;
            }
        }
        let rng = SystemRandom::new();
        let cert_doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).map_err(|_| anyhow!("key generation failed"))?;
        let cert_key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, cert_doc.as_ref(), &rng).map_err(|_| anyhow!("bad key"))?;
        let spki = crate::x509::spki_der(cert_key.public_key().as_ref());
        let csr = crate::x509::build_csr(&o.domain, &spki, &cert_key)?;
        let finalize = order.get("finalize").and_then(Value::as_str).unwrap_or_default().to_string();
        a.post(&finalize, Some(&json!({ "csr": b64u(&csr) }))).await?;
        let mut i = 0;
        while order.get("status").and_then(Value::as_str) != Some("valid") {
            if order.get("status").and_then(Value::as_str) == Some("invalid") || i > 60 {
                bail!("the CA did not issue the certificate");
            }
            i += 1;
            tokio::time::sleep(poll).await;
            order = a.post(&order_url, None).await?.json()?;
        }
        let cert_url = order.get("certificate").and_then(Value::as_str).unwrap_or_default().to_string();
        let cert_pem = a.post(&cert_url, None).await?.text();
        Ok((cert_pem, to_pem("PRIVATE KEY", cert_doc.as_ref())))
    }
    .await;
    if let Some(c) = &o.clear_txt {
        let _ = c().await;
    }
    result
}

// ---- programs ---------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct RunResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// External programs for internet reach (tailscale, cloudflared): never through a shell.
pub trait Runner: Send + Sync {
    fn run<'a>(&'a self, cmd: &'a str, args: &'a [String], timeout: Option<Duration>) -> BoxFut<'a, RunResult>;
    /// A long-running child with its stderr piped (the Cloudflare tunnel).
    fn spawn(&self, cmd: &str, args: &[String]) -> std::io::Result<tokio::process::Child>;
}

/// Runs programs from PATH (or `path`, when given). A missing program is code 127, like a shell.
#[derive(Default)]
pub struct ExecRunner {
    pub path: Option<std::ffi::OsString>,
}

impl ExecRunner {
    fn command(&self, cmd: &str, args: &[String]) -> tokio::process::Command {
        let mut c = tokio::process::Command::new(cmd);
        c.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
        if let Some(p) = &self.path {
            c.env("PATH", p);
        }
        #[cfg(windows)]
        c.creation_flags(0x0800_0000); // no console window
        c
    }
}

impl Runner for ExecRunner {
    fn run<'a>(&'a self, cmd: &'a str, args: &'a [String], timeout: Option<Duration>) -> BoxFut<'a, RunResult> {
        Box::pin(async move {
            let mut c = self.command(cmd, args);
            c.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
            let child = match c.spawn() {
                Ok(ch) => ch,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return RunResult { code: 127, stdout: String::new(), stderr: format!("{cmd}: not found") },
                Err(e) => return RunResult { code: 1, stdout: String::new(), stderr: e.to_string() },
            };
            // SIGKILL on timeout (kill_on_drop): a CLI waiting on a prompt ignores SIGTERM
            match tokio::time::timeout(timeout.unwrap_or(Duration::from_secs(30)), child.wait_with_output()).await {
                Ok(Ok(out)) => RunResult { code: out.status.code().unwrap_or(1), stdout: String::from_utf8_lossy(&out.stdout).into_owned(), stderr: String::from_utf8_lossy(&out.stderr).into_owned() },
                Ok(Err(e)) => RunResult { code: 1, stdout: String::new(), stderr: e.to_string() },
                Err(_) => RunResult { code: 1, stdout: String::new(), stderr: String::new() },
            }
        })
    }

    fn spawn(&self, cmd: &str, args: &[String]) -> std::io::Result<tokio::process::Child> {
        let mut c = self.command(cmd, args);
        c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
        c.spawn()
    }
}

// ---- tunnels ----------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct TunnelStatus {
    pub provider: &'static str,
    /// missing | logged-out | off | on | error
    pub state: &'static str,
    pub host: Option<String>,
    pub error: Option<String>,
    pub fix: Option<String>,
}

impl TunnelStatus {
    fn new(provider: &'static str, state: &'static str) -> TunnelStatus {
        TunnelStatus { provider, state, host: None, error: None, fix: None }
    }
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("provider".into(), json!(self.provider));
        m.insert("state".into(), json!(self.state));
        for (k, v) in [("host", &self.host), ("error", &self.error), ("fix", &self.fix)] {
            if let Some(v) = v {
                m.insert(k.into(), json!(v));
            }
        }
        Value::Object(m)
    }
}

fn last_line(s: &str) -> String {
    let lines: Vec<&str> = s.trim().split('\n').filter(|l| !l.is_empty()).collect();
    lines.last().map(|l| crate::guest::js_slice(l, 300)).unwrap_or_default()
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

pub type PortFn = Arc<dyn Fn() -> u16 + Send + Sync>;

pub struct Tailscale {
    run: Arc<dyn Runner>,
    port: PortFn,
    enabling: Mutex<Option<futures_util::future::Shared<BoxFut<'static, TunnelStatus>>>>,
}

impl Tailscale {
    pub fn new(run: Arc<dyn Runner>, port: PortFn) -> Arc<Tailscale> {
        Arc::new(Tailscale { run, port, enabling: Mutex::new(None) })
    }

    async fn me(&self) -> TunnelStatus {
        let r = self.run.run("tailscale", &args(&["status", "--json"]), None).await;
        if r.code == 127 {
            return TunnelStatus { fix: Some("Install Tailscale (https://tailscale.com/download), then run: sudo tailscale up".into()), ..TunnelStatus::new("tailscale", "missing") };
        }
        let j: Value = serde_json::from_str(&r.stdout).unwrap_or(json!({}));
        let dns = j.get("Self").and_then(|s| s.get("DNSName")).and_then(Value::as_str).filter(|d| !d.is_empty());
        match dns {
            Some(d) if j.get("BackendState").and_then(Value::as_str) == Some("Running") => TunnelStatus { host: Some(d.strip_suffix('.').unwrap_or(d).to_string()), ..TunnelStatus::new("tailscale", "off") },
            _ => TunnelStatus { fix: Some("Run: sudo tailscale up".into()), ..TunnelStatus::new("tailscale", "logged-out") },
        }
    }

    pub async fn status(&self) -> TunnelStatus {
        let s = self.me().await;
        if s.state != "off" {
            return s;
        }
        let f = self.run.run("tailscale", &args(&["funnel", "status", "--json"]), None).await;
        let prefix = format!("{}:443", s.host.as_deref().unwrap_or(""));
        let on = serde_json::from_str::<Value>(&f.stdout).ok().and_then(|j| j.get("AllowFunnel").and_then(Value::as_object).map(|m| m.iter().any(|(k, v)| v.as_bool() == Some(true) && k.starts_with(&prefix)))).unwrap_or(false);
        TunnelStatus { state: if on { "on" } else { "off" }, ..s }
    }

    /// One attempt at a time: a second call while one runs gets the same answer.
    pub async fn enable(self: &Arc<Self>) -> TunnelStatus {
        use futures_util::FutureExt;
        let fut = {
            let mut g = self.enabling.lock().unwrap();
            match &*g {
                Some(f) => f.clone(),
                None => {
                    let me = self.clone();
                    let f: BoxFut<'static, TunnelStatus> = Box::pin(async move {
                        let r = me.enable_once().await;
                        *me.enabling.lock().unwrap() = None;
                        r
                    });
                    let s = f.shared();
                    *g = Some(s.clone());
                    s
                }
            }
        };
        fut.await
    }

    async fn enable_once(&self) -> TunnelStatus {
        let s = self.me().await;
        if s.state != "off" {
            return s;
        }
        // --yes: never wait on a prompt; a tailnet without Funnel answers with the page that allows it
        let target = format!("http://127.0.0.1:{}", (self.port)());
        let r = self.run.run("tailscale", &args(&["funnel", "--bg", "--yes", "--https=443", &target]), Some(Duration::from_secs(60))).await;
        if r.code != 0 {
            let out = format!("{}\n{}", r.stdout, r.stderr);
            let approve = out.find("https://login.tailscale.com/").map(|i| out[i..].split(char::is_whitespace).next().unwrap_or("").to_string()).filter(|u| u.len() > "https://login.tailscale.com/".len());
            let lower = out.to_lowercase();
            let fix = if lower.contains("access denied") || lower.contains("permission") || lower.contains("operator") {
                "Run once: sudo tailscale set --operator=$USER".to_string()
            } else if let Some(a) = &approve {
                format!("Open {a} and allow Funnel (and HTTPS certificates), then press Apply")
            } else {
                "Allow Funnel for this device in the Tailscale admin console (Access controls → nodeAttrs \"funnel\"), then try again".to_string()
            };
            let error = if approve.is_some() { "Funnel is not allowed on your tailnet yet".to_string() } else { last_line(if r.stderr.is_empty() { &r.stdout } else { &r.stderr }) };
            return TunnelStatus { state: "error", error: Some(error), fix: Some(fix), ..s };
        }
        TunnelStatus { state: "on", ..s }
    }

    pub async fn disable(&self) {
        self.run.run("tailscale", &args(&["funnel", "--https=443", "off"]), None).await;
    }
}

#[cfg(unix)]
extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

fn signal(pid: u32, sig: i32) {
    #[cfg(unix)]
    // SAFETY: kill(2) on our own child's pid.
    unsafe {
        kill(pid as i32, sig);
    }
    #[cfg(windows)]
    {
        let _ = sig; // Windows has one way to end a program without a window
        crate::os::end_process(pid);
    }
}

#[derive(Default)]
struct CfState {
    want: bool,
    attempt: usize,
    pid: Option<u32>,
    exited: Option<tokio::sync::watch::Receiver<bool>>,
    timer: Option<tokio::task::JoinHandle<()>>,
    last_error: Option<String>,
}

/// A Cloudflare named tunnel "meshdrop" on a hostname of the owner's domain, run as our child process.
pub struct Cloudflare {
    run: Arc<dyn Runner>,
    port: PortFn,
    host: String,
    backoff: Vec<u64>,
    st: Mutex<CfState>,
}

impl Cloudflare {
    pub fn new(run: Arc<dyn Runner>, port: PortFn, host: &str, backoff_ms: Option<Vec<u64>>) -> Arc<Cloudflare> {
        Arc::new(Cloudflare { run, port, host: host.into(), backoff: backoff_ms.unwrap_or_else(|| vec![1000, 5000, 15000, 60000]), st: Mutex::new(CfState::default()) })
    }

    fn with(&self, state: &'static str) -> TunnelStatus {
        TunnelStatus { host: Some(self.host.clone()), ..TunnelStatus::new("cloudflare", state) }
    }

    async fn check(&self) -> Option<TunnelStatus> {
        let r = self.run.run("cloudflared", &args(&["tunnel", "list", "--output", "json"]), None).await;
        if r.code == 127 {
            return Some(TunnelStatus { fix: Some("Install cloudflared (https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/downloads/)".into()), ..self.with("missing") });
        }
        if r.code != 0 {
            let msg = last_line(if r.stderr.is_empty() { &r.stdout } else { &r.stderr });
            let l = msg.to_lowercase();
            if l.contains("cert") || l.contains("login") || l.contains("origin") {
                return Some(TunnelStatus { fix: Some("Run once: cloudflared tunnel login".into()), ..self.with("logged-out") });
            }
            return Some(TunnelStatus { error: Some(msg), ..self.with("error") });
        }
        let list: Vec<Value> = serde_json::from_str(if r.stdout.is_empty() { "[]" } else { &r.stdout }).unwrap_or_default();
        if !list.iter().any(|t| t.get("name").and_then(Value::as_str) == Some("meshdrop")) {
            let c = self.run.run("cloudflared", &args(&["tunnel", "create", "meshdrop"]), None).await;
            if c.code != 0 {
                return Some(TunnelStatus { error: Some(last_line(if c.stderr.is_empty() { &c.stdout } else { &c.stderr })), ..self.with("error") });
            }
        }
        None
    }

    pub fn status(&self) -> TunnelStatus {
        let st = self.st.lock().unwrap();
        if st.pid.is_some() {
            return self.with("on");
        }
        match &st.last_error {
            Some(e) => TunnelStatus { error: Some(e.clone()), ..self.with("error") },
            None => self.with("off"),
        }
    }

    pub async fn enable(self: &Arc<Self>) -> TunnelStatus {
        if let Some(bad) = self.check().await {
            return bad;
        }
        let d = self.run.run("cloudflared", &args(&["tunnel", "route", "dns", "--overwrite-dns", "meshdrop", &self.host]), None).await;
        if d.code != 0 && !format!("{}{}", d.stderr, d.stdout).to_lowercase().contains("already exists") {
            return TunnelStatus { error: Some(last_line(if d.stderr.is_empty() { &d.stdout } else { &d.stderr })), fix: Some(format!("Make sure {} is on a domain in your Cloudflare account", self.host)), ..self.with("error") };
        }
        {
            let mut st = self.st.lock().unwrap();
            st.want = true;
            st.attempt = 0;
            st.last_error = None;
        }
        self.start();
        self.status()
    }

    fn start(self: &Arc<Self>) {
        let mut st = self.st.lock().unwrap();
        if !st.want || st.pid.is_some() {
            return;
        }
        let url = format!("http://127.0.0.1:{}", (self.port)());
        let mut child = match self.run.spawn("cloudflared", &args(&["tunnel", "--no-autoupdate", "run", "--url", &url, "meshdrop"])) {
            Ok(c) => c,
            Err(e) => {
                drop(st);
                self.exited(format!("cloudflared exited (signal): {e}"));
                return;
            }
        };
        st.pid = child.id();
        let (tx, rx) = tokio::sync::watch::channel(false);
        st.exited = Some(rx);
        drop(st);
        let tail = Arc::new(Mutex::new(String::new()));
        if let Some(mut err) = child.stderr.take() {
            let (tail, me) = (tail.clone(), self.clone());
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let mut buf = vec![0u8; 4096];
                while let Ok(n) = err.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let mut t = tail.lock().unwrap();
                    t.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if t.len() > 2000 {
                        let cut = t.len() - 2000;
                        let cut = (cut..t.len()).find(|&i| t.is_char_boundary(i)).unwrap_or(t.len());
                        t.replace_range(..cut, "");
                    }
                    if t.to_lowercase().contains("registered tunnel connection") {
                        me.st.lock().unwrap().attempt = 0;
                    }
                }
            });
        }
        let me = self.clone();
        tokio::spawn(async move {
            let status = child.wait().await;
            let _ = tx.send(true);
            let code = status.ok().and_then(|s| s.code()).map(|c| c.to_string()).unwrap_or_else(|| "signal".into());
            let t = tail.lock().unwrap().clone();
            me.st.lock().unwrap().pid = None;
            me.exited(format!("cloudflared exited ({code}): {}", last_line(&t)));
        });
    }

    fn exited(self: &Arc<Self>, error: String) {
        let mut st = self.st.lock().unwrap();
        st.pid = None;
        if !st.want {
            return;
        }
        st.last_error = Some(error);
        let wait = *self.backoff.get(st.attempt.min(self.backoff.len().saturating_sub(1))).unwrap_or(&60_000);
        st.attempt += 1;
        let me = self.clone();
        st.timer = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            me.start();
        }));
    }

    pub async fn disable(&self) {
        let (pid, exited) = {
            let mut st = self.st.lock().unwrap();
            st.want = false;
            if let Some(t) = st.timer.take() {
                t.abort();
            }
            st.last_error = None;
            (st.pid.take(), st.exited.take())
        };
        if let (Some(pid), Some(mut rx)) = (pid, exited) {
            if !*rx.borrow() {
                signal(pid, 15);
                if tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|e| *e)).await.is_err() {
                    signal(pid, 9);
                }
            }
        }
    }
}

// ---- the manager ------------------------------------------------------------------------------

/// Serves the hub (WebSocket and /l/ links) on the public HTTPS listener. The peer's address is in
/// the request's extensions.
pub type PublicHandler = Arc<dyn Fn(Req) -> BoxFut<'static, Resp> + Send + Sync>;
/// Makes the first URL this hub's internet URL, replacing the second (if any).
pub type PublishFn = Arc<dyn Fn(Option<String>, Option<String>) -> BoxFut<'static, Result<()>> + Send + Sync>;

pub struct ReachEnv {
    pub home: PathBuf,
    pub ingress_port: PortFn,
    pub attach_public: PublicHandler,
    pub publish: PublishFn,
    pub runner: Arc<dyn Runner>,
    pub acme_directory: Option<String>,
    pub duckdns_url: Option<String>,
    pub detect: DetectOptions,
    /// Time to wait for the TXT record (tests: 0).
    pub propagation_ms: Option<u64>,
}

const MODES: [&str; 4] = ["off", "tailscale", "cloudflare", "port-forward"];
const DAY: i64 = 86_400_000;

/// `^(?=.{1,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$`, case-insensitive.
fn host_ok(h: &str) -> bool {
    let h = h.to_ascii_lowercase();
    if !(1..=253).contains(&h.len()) {
        return false;
    }
    let labels: Vec<&str> = h.split('.').collect();
    let (tld, rest) = labels.split_last().expect("split gives one");
    !rest.is_empty()
        && (2..=63).contains(&tld.len())
        && tld.bytes().all(|c| c.is_ascii_lowercase())
        && rest.iter().all(|l| (1..=63).contains(&l.len()) && l.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') && !l.starts_with('-') && !l.ends_with('-'))
}

fn duck_config_ok(d: &str) -> bool {
    // /^[a-z0-9-]{1,63}(\.duckdns\.org)?$/i
    let lower = d.to_ascii_lowercase();
    let base = lower.strip_suffix(".duckdns.org").unwrap_or(&lower);
    (1..=63).contains(&base.len()) && base.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

fn token_ok(t: &str) -> bool {
    (8..=64).contains(&t.len()) && t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

struct Live {
    cfg: Map<String, Value>,
    status: Map<String, Value>,
    cloudflare: Option<Arc<Cloudflare>>,
    server: Option<PublicServer>,
    igd: Option<Igd>,
    renew: Option<tokio::task::JoinHandle<()>>,
    published: Option<String>,
    last_detection: Option<Detection>,
}

struct PublicServer {
    stop: tokio::sync::watch::Sender<bool>,
    certs: Arc<std::sync::RwLock<Arc<rustls::sign::CertifiedKey>>>,
}

pub struct ReachManager {
    e: ReachEnv,
    dir: PathBuf,
    tailscale: Arc<Tailscale>,
    live: Mutex<Live>,
    /// One set/start/stop at a time.
    op: tokio::sync::Mutex<()>,
}

fn status_map(mode: &str, state: &str, token_set: bool) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("mode".into(), json!(mode));
    m.insert("state".into(), json!(state));
    m.insert("tokenSet".into(), json!(token_set));
    m
}

fn num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
}

impl ReachManager {
    pub fn new(e: ReachEnv) -> Arc<ReachManager> {
        let dir = e.home.join("reach");
        let tailscale = Tailscale::new(e.runner.clone(), e.ingress_port.clone());
        let cfg = std::fs::read(dir.join("config.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_else(|| {
            let mut m = Map::new();
            m.insert("mode".into(), json!("off"));
            m
        });
        let mode = cfg.get("mode").and_then(Value::as_str).unwrap_or("off").to_string();
        let token = dir.join("duckdns-token").exists();
        Arc::new(ReachManager {
            e,
            dir,
            tailscale,
            live: Mutex::new(Live { status: status_map(&mode, "off", token), cfg, cloudflare: None, server: None, igd: None, renew: None, published: None, last_detection: None }),
            op: tokio::sync::Mutex::new(()),
        })
    }

    fn mode(&self) -> String {
        self.live.lock().unwrap().cfg.get("mode").and_then(Value::as_str).unwrap_or("off").to_string()
    }

    fn cfg_str(&self, k: &str) -> Option<String> {
        self.live.lock().unwrap().cfg.get(k).and_then(Value::as_str).map(str::to_string)
    }

    pub fn config(&self) -> Value {
        Value::Object(self.live.lock().unwrap().cfg.clone())
    }

    fn token_set(&self) -> bool {
        self.dir.join("duckdns-token").exists()
    }

    pub fn status(&self) -> Value {
        let l = self.live.lock().unwrap();
        let mut s = l.status.clone();
        if l.cfg.get("mode").and_then(Value::as_str) == Some("cloudflare") {
            if let Some(cf) = &l.cloudflare {
                let c = cf.status();
                let state = match c.state {
                    "on" => json!("on"),
                    "off" => s.get("state").cloned().unwrap_or(json!("off")),
                    _ => json!("error"),
                };
                s.insert("state".into(), state);
                if let Some(e) = c.error {
                    s.insert("error".into(), json!(e));
                }
                return Value::Object(s);
            }
        }
        s.insert("tokenSet".into(), json!(self.token_set()));
        Value::Object(s)
    }

    pub fn last_detection(&self) -> Value {
        self.live.lock().unwrap().last_detection.as_ref().map(Detection::to_json).unwrap_or(Value::Null)
    }

    pub async fn detect(&self) -> Value {
        let d = detect(&self.e.detect).await;
        let j = d.to_json();
        self.live.lock().unwrap().last_detection = Some(d);
        j
    }

    fn secret(&self, name: &str, value: &[u8]) -> Result<()> {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&self.dir)?;
        crate::trust::write_file_atomic(&self.dir.join(name), value, false)?;
        #[cfg(unix)]
        std::fs::set_permissions(self.dir.join(name), std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        Ok(())
    }

    fn validate(cfg: &Map<String, Value>, token: Option<&str>) -> Result<()> {
        let mode = cfg.get("mode").and_then(Value::as_str).unwrap_or("");
        if !MODES.contains(&mode) {
            bail!("unknown mode");
        }
        if mode == "cloudflare" && !host_ok(cfg.get("cloudflareHost").and_then(Value::as_str).unwrap_or("")) {
            bail!("enter the hostname on your Cloudflare domain, e.g. drop.example.com");
        }
        if mode == "port-forward" && !duck_config_ok(cfg.get("duckdnsDomain").and_then(Value::as_str).unwrap_or("")) {
            bail!("enter your DuckDNS name, e.g. myhub (for myhub.duckdns.org)");
        }
        for k in ["externalPort", "internalPort"] {
            match cfg.get(k) {
                None => {}
                Some(v) => {
                    let ok = v.as_f64().is_some_and(|p| p.fract() == 0.0 && (0.0..=65535.0).contains(&p));
                    if !ok {
                        bail!("invalid port");
                    }
                }
            }
        }
        if token.is_some_and(|t| !token_ok(t)) {
            bail!("that does not look like a DuckDNS token");
        }
        Ok(())
    }

    /// Switches mode (the previous one is turned off first) and remembers the choice.
    pub async fn set(self: &Arc<Self>, cfg: &Value, token: Option<&str>) -> Result<Value> {
        let cfg = cfg.as_object().cloned().unwrap_or_default();
        Self::validate(&cfg, token)?;
        let _g = self.op.lock().await;
        self.stop_inner(true).await;
        self.save(&Value::Object(cfg), token)?;
        Ok(self.start_inner().await)
    }

    /// Validates and remembers the choice without applying it.
    pub fn save(&self, cfg: &Value, token: Option<&str>) -> Result<()> {
        let mut cfg = cfg.as_object().cloned().unwrap_or_default();
        Self::validate(&cfg, token)?;
        if let Some(t) = token {
            self.secret("duckdns-token", t.as_bytes())?;
        }
        if let Some(d) = cfg.get("duckdnsDomain").and_then(Value::as_str).filter(|d| !d.is_empty()) {
            let n = duck_name(d);
            cfg.insert("duckdnsDomain".into(), json!(n));
        }
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&self.dir)?;
        crate::trust::write_file_atomic(&self.dir.join("config.json"), serde_json::to_string_pretty(&Value::Object(cfg.clone()))?.as_bytes(), false)?;
        self.live.lock().unwrap().cfg = cfg;
        Ok(())
    }

    /// Brings the saved mode up (engine start, or after set()). Never fails: errors land in status().
    pub async fn start(self: &Arc<Self>) -> Value {
        let _g = self.op.lock().await;
        self.start_inner().await
    }

    fn set_status(&self, s: Map<String, Value>) {
        self.live.lock().unwrap().status = s;
    }

    fn tunnel_failed(&self, mode: &str, t: &TunnelStatus) -> Value {
        let mut s = status_map(mode, if t.state == "error" { "error" } else { t.state }, self.token_set());
        if let Some(e) = &t.error {
            s.insert("error".into(), json!(e));
        }
        if let Some(f) = &t.fix {
            s.insert("fix".into(), json!(f));
        }
        self.set_status(s.clone());
        Value::Object(s)
    }

    async fn start_inner(self: &Arc<Self>) -> Value {
        let mode = self.mode();
        self.set_status(status_map(&mode, if mode == "off" { "off" } else { "starting" }, self.token_set()));
        let r: Result<()> = async {
            match mode.as_str() {
                "tailscale" => {
                    let t = self.tailscale.enable().await;
                    if t.state != "on" {
                        return Err(TunnelFailed(t).into());
                    }
                    let host = t.host.clone().unwrap_or_default();
                    self.up(format!("wss://{host}/mesh/v1/hub"), host, Map::new()).await
                }
                "cloudflare" => {
                    let cf = Cloudflare::new(self.e.runner.clone(), self.e.ingress_port.clone(), &self.cfg_str("cloudflareHost").unwrap_or_default(), None);
                    self.live.lock().unwrap().cloudflare = Some(cf.clone());
                    let c = cf.enable().await;
                    if c.state != "on" {
                        return Err(TunnelFailed(c).into());
                    }
                    let host = c.host.clone().unwrap_or_default();
                    self.up(format!("wss://{host}/mesh/v1/hub"), host, Map::new()).await
                }
                "port-forward" => self.port_forward().await,
                _ => Ok(()),
            }
        }
        .await;
        if let Err(e) = r {
            match e.downcast::<TunnelFailed>() {
                Ok(TunnelFailed(t)) => return self.tunnel_failed(&mode, &t),
                Err(e) => {
                    let mut l = self.live.lock().unwrap();
                    l.status.insert("state".into(), json!("error"));
                    l.status.insert("error".into(), json!(e.to_string()));
                }
            }
        }
        self.status()
    }

    async fn up(&self, url: String, host: String, extra: Map<String, Value>) -> Result<()> {
        let prev = self.live.lock().unwrap().published.clone();
        (self.e.publish)(Some(url.clone()), prev).await?;
        let mut s = Map::new();
        s.insert("mode".into(), json!(self.mode()));
        s.insert("state".into(), json!("on"));
        s.insert("url".into(), json!(url));
        s.insert("host".into(), json!(host));
        s.insert("tokenSet".into(), json!(self.token_set()));
        s.extend(extra);
        let mut l = self.live.lock().unwrap();
        l.published = Some(url);
        l.status = s;
        Ok(())
    }

    fn duck(&self) -> String {
        self.e.duckdns_url.clone().unwrap_or_else(|| DUCKDNS_URL.into())
    }

    async fn port_forward(self: &Arc<Self>) -> Result<()> {
        let domain = self.cfg_str("duckdnsDomain").unwrap_or_default();
        let host = format!("{domain}.duckdns.org");
        if !self.token_set() {
            bail!("enter your DuckDNS token");
        }
        let token = std::fs::read_to_string(self.dir.join("duckdns-token"))?.trim().to_string();
        let duck = self.duck();
        duckdns_update(&DuckUpdate { domain: domain.clone(), token: token.clone(), base_url: Some(duck.clone()), ..Default::default() }).await?;
        self.ensure_cert(&host, &domain, &token, &duck).await?;
        let (ext, internal) = {
            let l = self.live.lock().unwrap();
            (num(l.cfg.get("externalPort")).unwrap_or(443.0) as u16, num(l.cfg.get("internalPort")).unwrap_or(53322.0) as u16)
        };
        let (server, port) = self.listen_public(internal).await?;
        self.live.lock().unwrap().server = Some(server);
        let mapping = self.cfg_str("mapping").unwrap_or_else(|| "auto".into());
        let mapped = if mapping == "auto" { self.map(ext, port).await? } else { "manual" };
        let mut extra = Map::new();
        extra.insert("mapped".into(), json!(mapped));
        extra.insert("listenPort".into(), json!(port));
        extra.insert("certExpiresAt".into(), json!(self.cert_expiry().unwrap_or(0)));
        let url = format!("wss://{host}{}/mesh/v1/hub", if ext == 443 { String::new() } else { format!(":{ext}") });
        self.up(url, host.clone(), extra).await?;
        let me = Arc::downgrade(self);
        self.live.lock().unwrap().renew = Some(tokio::spawn(async move {
            let mut every = tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_millis(DAY as u64), Duration::from_millis(DAY as u64));
            loop {
                every.tick().await;
                let Some(m) = me.upgrade() else { return };
                m.renew_if_due(&host, &domain, &token, &duck).await;
            }
        }));
        Ok(())
    }

    fn certified_key(&self) -> Result<Arc<rustls::sign::CertifiedKey>> {
        let key_pem = std::fs::read_to_string(self.dir.join("key.pem"))?;
        let cert_pem = std::fs::read_to_string(self.dir.join("cert.pem"))?;
        let chain: Vec<rustls::pki_types::CertificateDer<'static>> = pem_blocks(&cert_pem, "CERTIFICATE").into_iter().map(Into::into).collect();
        let key = pem_blocks(&key_pem, "PRIVATE KEY").into_iter().next().ok_or_else(|| anyhow!("no key"))?;
        let provider = crate::tls::provider();
        let signing = provider.key_provider.load_private_key(rustls::pki_types::PrivateKeyDer::Pkcs8(key.into()))?;
        Ok(Arc::new(rustls::sign::CertifiedKey::new(chain, signing)))
    }

    async fn listen_public(&self, port: u16) -> Result<(PublicServer, u16)> {
        let certs = Arc::new(std::sync::RwLock::new(self.certified_key()?));
        let mut cfg = rustls::ServerConfig::builder_with_provider(crate::tls::provider())
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(Resolver(certs.clone())));
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
        let listener = crate::os::listen_everywhere(port).await?;
        let bound = listener.local_addr()?.port();
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let handler = self.e.attach_public.clone();
        tokio::spawn(async move {
            loop {
                let (tcp, peer) = tokio::select! {
                    _ = stopped.changed() => return,
                    a = listener.accept() => match a { Ok(a) => a, Err(_) => continue },
                };
                let (acceptor, handler, mut stopped) = (acceptor.clone(), handler.clone(), stopped.clone());
                tokio::spawn(async move {
                    let Ok(Ok(tls)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await else { return };
                    let svc = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
                        req.extensions_mut().insert(peer);
                        let h = handler.clone();
                        async move { Ok::<_, std::convert::Infallible>(h(req).await) }
                    });
                    let conn = hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(tls), svc).with_upgrades();
                    tokio::select! {
                        _ = conn => {}
                        _ = stopped.changed() => {}
                    }
                });
            }
        });
        Ok((PublicServer { stop, certs }, bound))
    }

    async fn map(&self, ext: u16, port: u16) -> Result<&'static str> {
        let attempt: Result<Igd> = async {
            let ssdp = SsdpOptions { timeout_ms: Some(self.e.detect.ssdp.timeout_ms.unwrap_or(2500)), ..self.e.detect.ssdp.clone() };
            let igd = igd_from_location(&ssdp_discover(&ssdp).await?).await?;
            let host = url::Url::parse(&igd.control)?.host_str().unwrap_or_default().to_string();
            let me = local_address_for(&host)?;
            upnp_map(&igd, &Mapping { external_port: ext, internal_port: port, internal_client: &me, description: "MeshDrop hub", lease_sec: 0 }).await?;
            Ok(igd)
        }
        .await;
        match attempt {
            Ok(igd) => {
                self.live.lock().unwrap().igd = Some(igd);
                return Ok("upnp");
            }
            Err(_) => self.live.lock().unwrap().igd = None,
        }
        if let Some(gw) = self.e.detect.gateway() {
            if pmp_map(&gw, port, ext, 7200, self.e.detect.natpmp_port, None).await.is_ok() {
                return Ok("natpmp");
            }
        }
        bail!("The router did not open port {ext} automatically: forward TCP {ext} to this PC's port {port} on your router, then choose \"I forwarded it myself\".")
    }

    fn cert(&self) -> Option<(i64, Vec<String>)> {
        let pem = std::fs::read_to_string(self.dir.join("cert.pem")).ok()?;
        crate::x509::cert_expiry_and_names(pem_blocks(&pem, "CERTIFICATE").first()?).ok()
    }

    fn cert_expiry(&self) -> Option<i64> {
        self.cert().map(|c| c.0)
    }

    async fn ensure_cert(&self, host: &str, domain: &str, token: &str, duck: &str) -> Result<()> {
        if let Some((exp, names)) = self.cert() {
            if exp - now_ms() > 30 * DAY && names.iter().any(|n| n == host) {
                return Ok(());
            }
        }
        let account = std::fs::read_to_string(self.dir.join("account.key")).ok().and_then(|p| pem_blocks(&p, "PRIVATE KEY").into_iter().next()).and_then(|d| AccountKey::from_pkcs8(&d).ok());
        let account = match account {
            Some(a) => a,
            None => {
                let a = AccountKey::generate()?;
                self.secret("account.key", a.pem().as_bytes())?;
                a
            }
        };
        let (staging, email) = {
            let l = self.live.lock().unwrap();
            (l.cfg.get("staging").and_then(Value::as_bool).unwrap_or(false), l.cfg.get("email").and_then(Value::as_str).filter(|e| !e.is_empty()).map(str::to_string))
        };
        let (d1, t1, u1) = (domain.to_string(), token.to_string(), duck.to_string());
        let (d2, t2, u2) = (d1.clone(), t1.clone(), u1.clone());
        let o = ObtainOptions {
            directory_url: self.e.acme_directory.clone().unwrap_or_else(|| if staging { LETS_ENCRYPT_STAGING.into() } else { LETS_ENCRYPT.into() }),
            account_key: account,
            domain: host.into(),
            email,
            set_txt: Box::new(move |txt| {
                let u = DuckUpdate { domain: d1.clone(), token: t1.clone(), txt: Some(txt), base_url: Some(u1.clone()), ..Default::default() };
                Box::pin(async move { duckdns_update(&u).await })
            }),
            clear_txt: Some(Box::new(move || {
                let u = DuckUpdate { domain: d2.clone(), token: t2.clone(), txt: Some(String::new()), clear_txt: true, base_url: Some(u2.clone()), ..Default::default() };
                Box::pin(async move { duckdns_update(&u).await })
            })),
            propagation_ms: self.e.propagation_ms,
            poll_ms: None,
        };
        let (cert_pem, key_pem) = obtain_certificate(&o).await?;
        self.secret("key.pem", key_pem.as_bytes())?;
        self.secret("cert.pem", cert_pem.as_bytes())?;
        Ok(())
    }

    async fn renew_if_due(&self, host: &str, domain: &str, token: &str, duck: &str) {
        let r: Result<()> = async {
            duckdns_update(&DuckUpdate { domain: domain.into(), token: token.into(), base_url: Some(duck.into()), ..Default::default() }).await?; // the address may have changed
            let before = self.cert_expiry();
            self.ensure_cert(host, domain, token, duck).await?;
            if self.cert_expiry() != before {
                let k = self.certified_key()?;
                if let Some(s) = &self.live.lock().unwrap().server {
                    *s.certs.write().unwrap() = k;
                }
            }
            let exp = self.cert_expiry().unwrap_or(0);
            self.live.lock().unwrap().status.insert("certExpiresAt".into(), json!(exp));
            Ok(())
        }
        .await;
        if let Err(e) = r {
            self.live.lock().unwrap().status.insert("error".into(), json!(format!("renewal: {e}")));
        }
    }

    /// Turns the current mode off (`unpublish`: also drop its URL from the list).
    pub async fn stop(&self, unpublish: bool) {
        let _g = self.op.lock().await;
        self.stop_inner(unpublish).await
    }

    async fn stop_inner(&self, unpublish: bool) {
        let (cf, server, igd, published) = {
            let mut l = self.live.lock().unwrap();
            if let Some(r) = l.renew.take() {
                r.abort();
            }
            (l.cloudflare.take(), l.server.take(), l.igd.take(), l.published.clone())
        };
        if let Some(cf) = cf {
            cf.disable().await;
        }
        let mode = self.mode();
        if unpublish && mode == "tailscale" {
            self.tailscale.disable().await;
        }
        if let Some(s) = server {
            let _ = s.stop.send(true);
        }
        if let (true, Some(igd)) = (unpublish, igd) {
            let ext = num(self.live.lock().unwrap().cfg.get("externalPort")).unwrap_or(443.0) as u16;
            let _ = upnp_unmap(&igd, ext).await;
        }
        if let (true, Some(p)) = (unpublish, published) {
            let _ = (self.e.publish)(None, Some(p)).await;
            self.live.lock().unwrap().published = None;
        }
        self.set_status(status_map(&mode, "off", self.token_set()));
    }
}

#[derive(Debug)]
struct TunnelFailed(TunnelStatus);

impl std::fmt::Display for TunnelFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.state)
    }
}

impl std::error::Error for TunnelFailed {}

#[derive(Debug)]
struct Resolver(Arc<std::sync::RwLock<Arc<rustls::sign::CertifiedKey>>>);

impl rustls::server::ResolvesServerCert for Resolver {
    fn resolve(&self, _hello: rustls::server::ClientHello<'_>) -> Option<Arc<rustls::sign::CertifiedKey>> {
        Some(self.0.read().unwrap().clone())
    }
}

/// A plain text answer (the test listener's handler).
pub fn text_response(status: u16, text: String) -> Resp {
    let body: Body = Full::new(Bytes::from(text)).map_err(|never| match never {}).boxed_unsync();
    hyper::Response::builder().status(status).header("content-type", "text/plain").body(body).unwrap()
}

/// The peer's address on a public request.
pub fn peer_of(req: &Req) -> Option<SocketAddr> {
    req.extensions().get::<SocketAddr>().copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(tag("<a><u:NewExternalIPAddress> 1.2.3.4 </u:NewExternalIPAddress></a>", "NewExternalIPAddress").as_deref(), Some("1.2.3.4"));
        assert_eq!(tag("<ServiceType>x</serviceType>", "serviceType").as_deref(), Some("x"));
        assert_eq!(tag("<serviceTypeX>x</serviceTypeX>", "serviceType"), None);
        assert!(wan_service("urn:schemas-upnp-org:service:WANPPPConnection:1") && !wan_service("urn:schemas-upnp-org:service:WANCommonInterfaceConfig:1"));
        assert!(is_shared("100.64.0.1") && !is_shared("100.128.0.1") && !is_shared("1.2.3"));
        assert!(host_ok("drop.example.com") && !host_ok("example") && !host_ok("-a.example.com") && !host_ok("a.b.c1"));
        assert!(duck_config_ok("MyHub.duckdns.org") && !duck_config_ok("bad name"));
        assert_eq!(duck_name("MyHub.DuckDNS.org"), "myhub");
        assert_eq!(form("a b&c"), "a+b%26c");
    }
}
