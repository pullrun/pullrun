// Copyright 2026 Mohammed Boukaba.
// SPDX-License-Identifier: Apache-2.0

//! Credential-injecting egress proxy (HTTPS MITM).
//!
//! Workloads are configured to use this proxy and trust a per-runtime CA.
//! On CONNECT the proxy terminates TLS with a certificate for the target
//! host, injects the configured credential header, and re-originates TLS
//! to the real server. The sandbox never holds the secret.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock};

use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

/// One credential injection rule.
#[derive(Debug, Clone)]
pub struct CredentialRule {
    /// Exact hostname, e.g. `api.openai.com`.
    pub host: String,
    /// Header to inject, e.g. `authorization`.
    pub header: String,
    /// Secret name resolved through the provider.
    pub secret: String,
}

/// Secret lookup callback. Returns the plaintext secret.
pub type SecretProvider = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

struct HostCertResolver {
    ca: Arc<RwLock<Arc<Ca>>>,
}

impl std::fmt::Debug for HostCertResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostCertResolver")
    }
}

impl ResolvesServerCert for HostCertResolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let host = hello.server_name()?.to_string();
        let ca = Arc::clone(&*self.ca.read().expect("ca lock poisoned"));
        match ca.leaf(&host) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(%host, error = %e, "egress proxy: could not mint leaf cert");
                None
            }
        }
    }
}

/// Runtime CA and per-host leaf certificate cache.
/// Read request bytes up to and including the blank line that ends the
/// headers, without consuming anything past it.
async fn read_connect_head(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    const MAX_HEAD: usize = 16 * 1024;
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("connection closed before CONNECT headers completed".into());
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            return Ok(buf);
        }
        if buf.len() > MAX_HEAD {
            return Err("CONNECT headers too large".into());
        }
    }
}

pub struct Ca {
    /// CA parameters, key and certificate. `CertifiedIssuer` owns all three,
    /// which is what rcgen 0.14 needs to sign leaves.
    issuer: CertifiedIssuer<'static, KeyPair>,
    cache: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

impl std::fmt::Debug for Ca {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ca")
    }
}

impl Ca {
    pub fn generate() -> Result<Self, String> {
        let mut params = CertificateParams::new(Vec::new()).map_err(|e| e.to_string())?;
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, "Pullrun Egress CA");
        let key = KeyPair::generate().map_err(|e| e.to_string())?;
        let issuer = CertifiedIssuer::self_signed(params, key).map_err(|e| e.to_string())?;
        Ok(Self {
            issuer,
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// PEM-encoded CA certificate, for mounting into sandboxes.
    pub fn pem(&self) -> String {
        self.issuer.pem()
    }

    fn leaf(&self, host: &str) -> Result<Arc<CertifiedKey>, String> {
        if let Some(c) = self.cache.lock().expect("ca cache poisoned").get(host) {
            return Ok(Arc::clone(c));
        }
        let params = CertificateParams::new(vec![host.to_string()]).map_err(|e| e.to_string())?;
        let leaf_key = KeyPair::generate().map_err(|e| e.to_string())?;
        let leaf = params
            .signed_by(&leaf_key, &self.issuer)
            .map_err(|e| e.to_string())?;
        let cert_der = leaf.der().clone();
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
        let signing = rustls::crypto::ring::sign::any_supported_type(&key_der)
            .map_err(|e| format!("leaf signing key: {e}"))?;
        let certified = Arc::new(CertifiedKey::new(vec![cert_der], signing));
        self.cache
            .lock()
            .expect("ca cache poisoned")
            .insert(host.to_string(), Arc::clone(&certified));
        Ok(certified)
    }
}

/// Credential-injecting proxy.
#[derive(Clone)]
pub struct CredentialProxy {
    ca: Arc<RwLock<Arc<Ca>>>,
    rules: Arc<Vec<CredentialRule>>,
    secrets: SecretProvider,
    server_config: Arc<rustls::ServerConfig>,
}

impl std::fmt::Debug for CredentialProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CredentialProxy")
    }
}

impl CredentialProxy {
    pub fn new(rules: Vec<CredentialRule>, secrets: SecretProvider) -> Result<Self, String> {
        let ca = Arc::new(RwLock::new(Arc::new(Ca::generate()?)));
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(HostCertResolver {
                ca: Arc::clone(&ca),
            }));
        Ok(Self {
            ca,
            rules: Arc::new(rules),
            secrets,
            server_config: Arc::new(server_config),
        })
    }

    pub fn ca_pem(&self) -> String {
        self.ca.read().expect("ca lock poisoned").pem()
    }

    /// Replace the runtime CA. Existing sandboxes must be restarted with
    /// the new CA before their next TLS connection.
    pub fn rotate_ca(&self) -> Result<String, String> {
        let new = Arc::new(Ca::generate()?);
        let pem = new.pem();
        *self.ca.write().expect("ca lock poisoned") = new;
        Ok(pem)
    }

    fn rule_for(&self, host: &str) -> Option<&CredentialRule> {
        self.rules.iter().find(|r| r.host == host)
    }

    pub async fn serve(self, listener: TcpListener) -> std::io::Result<()> {
        loop {
            let (stream, peer) = listener.accept().await?;
            if !is_allowed_peer(peer.ip()) {
                tracing::warn!(%peer, "egress proxy: rejecting client outside local networks");
                continue;
            }
            let proxy = self.clone();
            tokio::spawn(async move {
                if let Err(e) = proxy.handle(stream).await {
                    tracing::debug!(%peer, error = %e, "egress proxy connection ended");
                }
            });
        }
    }

    async fn handle(&self, mut stream: TcpStream) -> Result<(), String> {
        tracing::debug!("egress proxy: connection accepted, reading CONNECT head");
        // Read the CONNECT request one byte at a time, up to the blank line.
        //
        // This must not read ahead: the very next bytes on the wire are the
        // client's TLS ClientHello, and they have to stay in the socket for
        // `TlsAcceptor::accept`. A `BufReader` here pulls up to 8 KiB into an
        // internal buffer that is dropped when the reader goes out of scope,
        // so when a client sends CONNECT and ClientHello together the
        // handshake stalls forever waiting for bytes that were already
        // consumed. CONNECT headers are ~150 bytes, so byte-wise reads are
        // cheap and make over-reading impossible.
        let header_bytes = read_connect_head(&mut stream).await?;
        let head = String::from_utf8_lossy(&header_bytes);
        let mut lines = head.split("\r\n");
        let request_line = lines.next().unwrap_or_default().to_string();
        let mut headers = Vec::new();
        for line in lines {
            if line.is_empty() {
                break;
            }
            headers.push(line.trim_end().to_string());
        }

        let parts: Vec<&str> = request_line.split_whitespace().collect();
        if parts.len() < 3 {
            return Err("malformed proxy request".into());
        }
        if parts[0] != "CONNECT" {
            let _ = stream
                .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nConnection: close\r\n\r\n")
                .await;
            return Ok(());
        }
        let authority = parts[1];
        let host = authority
            .rsplit_once(':')
            .map(|(h, _)| h)
            .unwrap_or(authority);
        let rule = match self.rule_for(host) {
            Some(r) => r.clone(),
            None => {
                let _ = stream
                    .write_all(b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n")
                    .await;
                return Ok(());
            }
        };
        stream
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .map_err(|e| e.to_string())?;

        let acceptor = TlsAcceptor::from(Arc::clone(&self.server_config));
        let mut tls = acceptor
            .accept(stream)
            .await
            .map_err(|e| format!("proxy TLS handshake: {e}"))?;

        // Read one HTTP request over the terminated TLS connection.
        let mut tls_reader = BufReader::new(&mut tls);
        let mut req_line = String::new();
        tls_reader
            .read_line(&mut req_line)
            .await
            .map_err(|e| e.to_string())?;
        if req_line.is_empty() {
            return Ok(());
        }
        let mut req_headers = Vec::new();
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            tls_reader
                .read_line(&mut line)
                .await
                .map_err(|e| e.to_string())?;
            if line == "\r\n" || line.is_empty() {
                break;
            }
            if let Some(v) = line
                .to_ascii_lowercase()
                .strip_prefix("content-length:")
                .and_then(|v| v.trim().parse::<usize>().ok())
            {
                content_length = v;
            }
            req_headers.push(line.trim_end().to_string());
        }
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            tls_reader
                .read_exact(&mut body)
                .await
                .map_err(|e| e.to_string())?;
        }

        // Connect upstream with real TLS.
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let client_config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(client_config));
        let port = authority
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(443);
        let upstream_tcp = TcpStream::connect((host, port))
            .await
            .map_err(|e| format!("connect {host}:{port}: {e}"))?;
        let server_name = ServerName::try_from(host.to_string())
            .map_err(|e| format!("server name {host}: {e}"))?;
        let mut upstream = connector
            .connect(server_name, upstream_tcp)
            .await
            .map_err(|e| format!("upstream TLS: {e}"))?;

        let secret = (self.secrets)(&rule.secret)
            .ok_or_else(|| format!("secret {} not found", rule.secret))?;
        let mut out = String::new();
        out.push_str(&req_line);
        for h in &req_headers {
            let lower = h.to_ascii_lowercase();
            if lower.starts_with("proxy-connection:")
                || lower.starts_with("connection:")
                || lower.starts_with(&format!("{}:", rule.header.to_ascii_lowercase()))
            {
                continue;
            }
            out.push_str(h);
            out.push_str("\r\n");
        }
        out.push_str(&format!("{}: {}\r\n", rule.header, secret));
        out.push_str("Connection: close\r\n\r\n");
        upstream
            .write_all(out.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        upstream.write_all(&body).await.map_err(|e| e.to_string())?;
        upstream.flush().await.map_err(|e| e.to_string())?;

        let mut resp_reader = BufReader::new(&mut upstream);
        let mut status = String::new();
        resp_reader
            .read_line(&mut status)
            .await
            .map_err(|e| e.to_string())?;
        let mut resp_headers = Vec::new();
        loop {
            let mut line = String::new();
            resp_reader
                .read_line(&mut line)
                .await
                .map_err(|e| e.to_string())?;
            if line == "\r\n" || line.is_empty() {
                break;
            }
            resp_headers.push(line);
        }
        let mut response = status;
        for h in resp_headers {
            response.push_str(&h);
        }
        response.push_str("\r\n");
        tls.write_all(response.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        tokio::io::copy(&mut resp_reader, &mut tls)
            .await
            .map_err(|e| e.to_string())?;
        tls.flush().await.map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Whether this peer may use the credential-injecting proxy.
///
/// Loopback and RFC 1918 sources are allowed, plus any address assigned to
/// this host. The host-address case matters: a bridge guest connecting to the
/// host's bridge IP can arrive with the host's *public* address as the peer,
/// because the kernel picks the source address from its outgoing route. Those
/// connections used to be rejected before a byte was read, so the guest saw
/// only a TCP connect timeout.
fn is_allowed_peer(ip: std::net::IpAddr) -> bool {
    // Order matters: the common cases must not touch the filesystem. The
    // local-address lookup reads /proc, which must never happen on the hot
    // path for every accepted connection.
    ip.is_loopback() || is_private_ip(ip) || local_addresses_cached().contains(&ip)
}

/// Local interface addresses, computed once.
fn local_addresses_cached() -> &'static [std::net::IpAddr] {
    static CACHE: std::sync::OnceLock<Vec<std::net::IpAddr>> = std::sync::OnceLock::new();
    CACHE.get_or_init(local_addresses)
}

/// Addresses assigned to this host's interfaces.
#[cfg(target_os = "linux")]
fn local_addresses() -> Vec<std::net::IpAddr> {
    // /proc/net/fib_trie lists each local address in a "|-- <ip>" leaf.
    let Ok(contents) = std::fs::read_to_string("/proc/net/fib_trie") else {
        return Vec::new();
    };
    contents
        .lines()
        .filter_map(|line| line.trim().strip_prefix("|-- "))
        .filter_map(|addr| addr.parse().ok())
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn local_addresses() -> Vec<std::net::IpAddr> {
    Vec::new()
}

fn is_private_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
        }
        std::net::IpAddr::V6(v6) => v6.is_loopback(),
    }
}

/// Bind a credential proxy listener.
pub async fn bind(addr: SocketAddr) -> std::io::Result<TcpListener> {
    TcpListener::bind(addr).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn connect_head_does_not_consume_following_bytes() {
        // Reproduces the pipelined case: CONNECT headers and the first
        // encrypted record arrive in a single write. The reader must stop
        // exactly at the blank line and leave the rest in the socket.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::spawn(async move {
            let mut sock = TcpStream::connect(addr).await.unwrap();
            let mut payload =
                b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n".to_vec();
            // Stand-in for the ClientHello that must survive.
            payload.extend_from_slice(b"\x16\x03\x01PIPELINED");
            sock.write_all(&payload).await.unwrap();
            sock
        });

        let (mut server_side, _) = listener.accept().await.unwrap();
        let head = read_connect_head(&mut server_side).await.unwrap();
        assert!(head.ends_with(b"\r\n\r\n"));
        assert!(!head.windows(9).any(|w| w == b"PIPELINED"));

        let mut rest = vec![0u8; 12];
        server_side.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b"\x16\x03\x01PIPELINED");

        drop(client.await.unwrap());
    }

    #[test]
    fn guard_admits_local_and_rfc1918_peers() {
        use std::net::IpAddr;
        // Guests on the bridge are RFC 1918 and loopback probes are local.
        assert!(is_allowed_peer("10.42.0.8".parse::<IpAddr>().unwrap()));
        assert!(is_allowed_peer("127.0.0.1".parse::<IpAddr>().unwrap()));
        assert!(is_allowed_peer("192.168.1.5".parse::<IpAddr>().unwrap()));
        // A routable stranger is still refused.
        assert!(!is_allowed_peer("8.8.8.8".parse::<IpAddr>().unwrap()));
    }

    #[test]
    fn rotate_replaces_the_runtime_ca() {
        let provider: SecretProvider = Arc::new(|_| None);
        let proxy = CredentialProxy::new(Vec::new(), provider).unwrap();
        let before = proxy.ca_pem();
        let after = proxy.rotate_ca().unwrap();
        assert_ne!(before, after);
        assert_ne!(proxy.ca_pem(), before);
    }
}
