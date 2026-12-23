//! Pinned mutual TLS, as in `tls.ts`. Peers present self-signed certificates, so there is no CA
//! and no expiry check: a peer is the SHA-256 of its certificate DER (its device id). The client
//! refuses any server whose certificate does not hash to the expected id before a single
//! application byte is written; the server asks for a client certificate, accepts any, and the
//! receiver API decides trust from [`peer_device_id`]. TLS 1.3 only.

use crate::identity::{device_id_of, Identity};
use anyhow::{anyhow, bail, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{ClientConfig, DigitallySignedStruct, DistinguishedName, ServerConfig, SignatureScheme};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::{client, server, TlsAcceptor, TlsConnector};

pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_millis(10_000);
pub const DEFAULT_REQUEST_IDLE_TIMEOUT: Duration = Duration::from_millis(30_000);
/// Responses on the pinned channel are small JSON or status bodies.
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

// ring, as everywhere else in the crate: no aws-lc build. Its provider has no post-quantum key
// exchange (deprecated for that reason); X25519 and P-256 match what Node and Android offer today.
#[allow(deprecated)]
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[allow(deprecated)]
fn algs() -> WebPkiSupportedAlgorithms {
    rustls::crypto::ring::default_provider().signature_verification_algorithms
}

/// Accepts any certificate (the pin is checked after the handshake) but still checks that the
/// peer holds the certificate's key: the handshake signature is verified as usual.
#[derive(Debug)]
struct AnyCert(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for AnyCert {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(m, c, d, &self.0)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(m, c, d, &self.0)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

impl ClientCertVerifier for AnyCert {
    fn offer_client_auth(&self) -> bool {
        true
    }
    fn client_auth_mandatory(&self) -> bool {
        false
    }
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: UnixTime) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(m, c, d, &self.0)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(m, c, d, &self.0)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

fn chain(id: &Identity) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
    (vec![CertificateDer::from(id.cert_der.clone())], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(id.pkcs8.clone())))
}

/// The mesh HTTPS server's TLS setup (`serverTlsOptions`).
pub fn server_config(id: &Identity) -> Result<Arc<ServerConfig>> {
    let (certs, key) = chain(id);
    let mut c = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(AnyCert(algs())))
        .with_single_cert(certs, key)?;
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(c))
}

pub fn client_config(id: &Identity) -> Result<Arc<ClientConfig>> {
    let (certs, key) = chain(id);
    let c = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCert(algs())))
        .with_client_auth_cert(certs, key)?;
    Ok(Arc::new(c))
}

/// The device id of a certificate chain's end-entity certificate.
fn id_of(certs: Option<&[CertificateDer<'_>]>) -> Option<String> {
    certs.and_then(|c| c.first()).map(|c| device_id_of(c.as_ref()))
}

/// Device id the client presented, or None.
pub fn peer_device_id(s: &server::TlsStream<TcpStream>) -> Option<String> {
    id_of(s.get_ref().1.peer_certificates())
}

/// The message of `PinMismatchError`.
pub fn pin_mismatch(expected: &str, actual: Option<&str>) -> anyhow::Error {
    anyhow!("TLS pin mismatch: expected device {expected}, peer presented {}", actual.unwrap_or("no certificate"))
}

/// Mutual TLS to `host:port`, returned only once the server's certificate hashes to `expected`.
/// A client for a public hub URL: standard CA validation (webpki roots), this device's certificate.
pub fn ca_client_config(id: &Identity) -> Result<Arc<ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let (certs, key) = chain(id);
    let c = ClientConfig::builder_with_provider(provider()).with_protocol_versions(&[&rustls::version::TLS13])?.with_root_certificates(roots).with_client_auth_cert(certs, key)?;
    Ok(Arc::new(c))
}

/// A client for public web servers (the watch party's Google Drive relay): CA validation, TLS 1.2 or 1.3.
pub fn web_client_config() -> Result<Arc<ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let c = ClientConfig::builder_with_provider(provider()).with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?.with_root_certificates(roots).with_no_client_auth();
    Ok(Arc::new(c))
}

/// A client that presents no certificate (a scan must not tell every host who we are).
pub fn anonymous_client_config() -> Result<Arc<ClientConfig>> {
    let c = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCert(algs())))
        .with_no_client_auth();
    Ok(Arc::new(c))
}

/// The LocalSend server: TLS 1.2 or 1.3 (LocalSend apps may speak only 1.2), no client certificate.
pub fn localsend_server_config(id: &Identity) -> Result<Arc<ServerConfig>> {
    let (certs, key) = chain(id);
    let mut c = ServerConfig::builder_with_provider(provider()).with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?.with_no_client_auth().with_single_cert(certs, key)?;
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(c))
}

/// A LocalSend client: TLS 1.2 or 1.3, any certificate (the caller pins its SHA-256), no client certificate.
pub fn localsend_client_config() -> Result<Arc<ClientConfig>> {
    let c = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCert(algs())))
        .with_no_client_auth();
    Ok(Arc::new(c))
}

/// The device id of the certificate a server presented.
pub fn server_device_id(s: &client::TlsStream<TcpStream>) -> Option<String> {
    id_of(s.get_ref().1.peer_certificates())
}

pub async fn connect_pinned(host: &str, port: u16, cfg: Arc<ClientConfig>, expected: &str, timeout: Duration) -> Result<client::TlsStream<TcpStream>> {
    let go = async {
        let tcp = TcpStream::connect((host, port)).await?;
        // the SNI name does not matter (no hostname check); an IP literal sends none
        let name = ServerName::try_from(host.to_string()).unwrap_or_else(|_| ServerName::try_from("meshdrop").unwrap());
        let tls = TlsConnector::from(cfg).connect(name, tcp).await?;
        let actual = id_of(tls.get_ref().1.peer_certificates());
        if actual.as_deref() != Some(expected) {
            return Err(pin_mismatch(expected, actual.as_deref()));
        }
        // live sound and camera frames go out as written
        tls.get_ref().0.set_nodelay(true)?;
        Ok(tls)
    };
    match tokio::time::timeout(timeout, go).await {
        Ok(r) => r,
        Err(_) => bail!("connection to {host}:{port} timed out after {} ms", timeout.as_millis()),
    }
}

#[derive(Debug)]
pub struct PinnedResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Bytes,
}

impl PinnedResponse {
    /// The body as JSON when the content type is application/json.
    pub fn json(&self) -> Result<Option<serde_json::Value>> {
        let is_json = self.content_type.as_deref().is_some_and(|c| c.to_ascii_lowercase().starts_with("application/json"));
        if !is_json || self.body.is_empty() {
            return Ok(None);
        }
        serde_json::from_slice(&self.body).map(Some).map_err(|_| anyhow!("invalid JSON in application/json response"))
    }
}

/// ONE HTTP/1.1 request over a pinned connection (`pinnedRequest` with a Buffer body). The
/// connection closes afterwards.
pub async fn pinned_request(tls: client::TlsStream<TcpStream>, method: &str, path: &str, body: Bytes, headers: &[(&str, String)], idle: Duration) -> Result<PinnedResponse> {
    let host = tls.get_ref().0.peer_addr().map(|a| a.to_string()).unwrap_or_else(|_| "meshdrop".into());
    let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls)).await?;
    let driver = tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut req = hyper::Request::builder().method(method).uri(path).header("host", host).header("connection", "close");
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let req = req.body(Full::new(body))?;
    let go = async {
        let res = send.send_request(req).await?;
        let status = res.status().as_u16();
        let content_type = res.headers().get("content-type").and_then(|v| v.to_str().ok()).map(String::from);
        let body = Limited::new(res.into_body(), MAX_RESPONSE_BYTES)
            .collect()
            .await
            .map_err(|e| if e.is::<http_body_util::LengthLimitError>() { anyhow!("response body exceeds {MAX_RESPONSE_BYTES} bytes") } else { anyhow!("{e}") })?
            .to_bytes();
        Ok::<_, anyhow::Error>(PinnedResponse { status, content_type, body })
    };
    let out = tokio::time::timeout(idle, go).await.map_err(|_| anyhow!("request timed out after {} ms of inactivity", idle.as_millis()))?;
    driver.abort();
    out
}

/// A request as the receiver API sees it: the TLS peer's device id comes with it.
pub type Request = hyper::Request<Incoming>;
pub type Response = hyper::Response<Full<Bytes>>;

/// Serves HTTP/1.1 with keep-alive on accepted TLS connections. `handle` gets the peer's device id
/// (None when it sent no certificate) and the request.
pub async fn serve<H, F>(listener: tokio::net::TcpListener, cfg: Arc<ServerConfig>, handle: H) -> Result<()>
where
    H: Fn(Option<Arc<str>>, Request) -> F + Clone + Send + Sync + 'static,
    F: std::future::Future<Output = Response> + Send + 'static,
{
    serve_ip(listener, cfg, move |peer, _ip, req| handle(peer, req)).await
}

/// `serve`, also giving the handler the peer's IP address. Connections may be upgraded (the hub's
/// WebSocket shares the device's HTTPS port).
pub async fn serve_ip<H, F>(listener: tokio::net::TcpListener, cfg: Arc<ServerConfig>, handle: H) -> Result<()>
where
    H: Fn(Option<Arc<str>>, Arc<str>, Request) -> F + Clone + Send + Sync + 'static,
    F: std::future::Future<Output = Response> + Send + 'static,
{
    let acceptor = TlsAcceptor::from(cfg);
    loop {
        let (tcp, addr) = crate::os::accept(&listener).await;
        let acceptor = acceptor.clone();
        let handle = handle.clone();
        tokio::spawn(async move {
            let _ = tcp.set_nodelay(true);
            let Ok(Ok(tls)) = tokio::time::timeout(DEFAULT_CONNECT_TIMEOUT, acceptor.accept(tcp)).await else { return };
            let peer: Option<Arc<str>> = peer_device_id(&tls).map(Arc::from);
            let ip: Arc<str> = Arc::from(addr.ip().to_string());
            let svc = hyper::service::service_fn(move |req| {
                let fut = handle(peer.clone(), ip.clone(), req);
                async move { Ok::<_, std::convert::Infallible>(fut.await) }
            });
            let _ = hyper::server::conn::http1::Builder::new().keep_alive(true).serve_connection(TokioIo::new(tls), svc).with_upgrades().await;
        });
    }
}

/// A JSON response with the given status.
pub fn json_response(status: u16, v: &serde_json::Value) -> Response {
    hyper::Response::builder().status(status).header("content-type", "application/json").body(Full::new(Bytes::from(v.to_string()))).unwrap()
}

/// Reads a request body up to `max` bytes.
pub async fn read_body(req: Request, max: usize) -> Result<Bytes> {
    Ok(Limited::new(req.into_body(), max).collect().await.map_err(|e| anyhow!("{e}"))?.to_bytes())
}
