//! A minimal scripted HTTP/1.1 server for remote-file tests.
//!
//! Each [`Route`] answers one exact request target (path and query) with a
//! fixed status, headers, and body. Unknown targets get `404`. Every response
//! closes its connection. [`Server::scripted`] instead asks a handler for each
//! response, so a test can change content between checks or answer
//! conditional requests; every server logs the requests it receives. [`Server::https`] wraps the same server in TLS with
//! a self-signed certificate for `localhost`/`127.0.0.1`, which the system
//! trust store must reject.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

/// One request as the server received it.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub target: String,
    /// Header names are lower-case.
    pub headers: Vec<(String, String)>,
    /// When the request line arrived.
    pub at: Instant,
}

impl Seen {
    /// The value of a header, by lower-case name.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Chooses the response to one request.
pub(crate) type Handler = Arc<dyn Fn(&Seen) -> Route + Send + Sync>;

/// One scripted response.
#[derive(Clone)]
pub(crate) struct Route {
    pub target: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// A `Content-Length` larger than the body, to cut a download short.
    pub declared: Option<usize>,
}

impl Route {
    /// A `200 OK` response with a body and optional Content-Type.
    pub(crate) fn ok(target: &str, content_type: Option<&str>, body: &[u8]) -> Self {
        Self {
            target: target.into(),
            status: 200,
            headers: content_type
                .map(|kind| vec![("Content-Type".into(), kind.into())])
                .unwrap_or_default(),
            body: body.to_vec(),
            declared: None,
        }
    }

    /// A redirect with the given status and `Location`.
    pub(crate) fn redirect(target: &str, status: u16, location: &str) -> Self {
        Self {
            target: target.into(),
            status,
            headers: vec![("Location".into(), location.into())],
            body: Vec::new(),
            declared: None,
        }
    }

    /// Any other status with an empty body.
    pub(crate) fn status(target: &str, status: u16) -> Self {
        Self {
            target: target.into(),
            status,
            headers: Vec::new(),
            body: Vec::new(),
            declared: None,
        }
    }
}

/// TLS options for [`Server::https_with`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Tls {
    /// Offer only TLS 1.2 instead of only TLS 1.3.
    pub tls12: bool,
    /// Sign the handshake with a key that does not match the certificate.
    pub mismatched_key: bool,
}

/// Always presents one certified key, whatever name the client asks for.
#[derive(Debug)]
struct Fixed(Arc<rustls::sign::CertifiedKey>);

impl rustls::server::ResolvesServerCert for Fixed {
    fn resolve(
        &self,
        _hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        Some(self.0.clone())
    }
}

/// A running server; dropping it stops the accept loop.
pub(crate) struct Server {
    pub port: u16,
    tls: bool,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    log: Arc<Mutex<Vec<Seen>>>,
    /// The loopback address listened on, used to wake the accept loop.
    address: std::net::IpAddr,
}

impl Server {
    /// Serve plain HTTP on an ephemeral loopback port.
    pub(crate) fn http(routes: Vec<Route>) -> Self {
        Self::start(fixed(routes), None)
    }

    /// Serve plain HTTP, asking `handler` for every response.
    pub(crate) fn scripted(handler: impl Fn(&Seen) -> Route + Send + Sync + 'static) -> Self {
        Self::start(Arc::new(handler), None)
    }

    /// Serve HTTPS with the untrusted test certificate, asking `handler`
    /// for every response.
    pub(crate) fn https_scripted(handler: impl Fn(&Seen) -> Route + Send + Sync + 'static) -> Self {
        Self::start(Arc::new(handler), Some(Self::https_config(Tls::default())))
    }

    /// Every request received so far, in arrival order.
    pub(crate) fn requests(&self) -> Vec<Seen> {
        self.log.lock().unwrap().clone()
    }

    /// Serve HTTPS with the bundled self-signed test certificate.
    pub(crate) fn https(routes: Vec<Route>) -> Self {
        Self::https_with(routes, Tls::default())
    }

    /// Serve HTTPS with the bundled self-signed certificate, limited to the
    /// given protocol version and optionally signing the handshake with a
    /// key that does not match the certificate.
    pub(crate) fn https_with(routes: Vec<Route>, tls: Tls) -> Self {
        Self::start(fixed(routes), Some(Self::https_config(tls)))
    }

    /// The TLS server configuration for [`Self::https_with`].
    fn https_config(tls: Tls) -> Arc<rustls::ServerConfig> {
        use rustls::{
            pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
            sign::CertifiedKey,
        };
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let versions: &[&rustls::SupportedProtocolVersion] = if tls.tls12 {
            &[&rustls::version::TLS12]
        } else {
            &[&rustls::version::TLS13]
        };
        let key: &[u8] = if tls.mismatched_key {
            include_bytes!("testdata/other_key.der")
        } else {
            include_bytes!("testdata/key.der")
        };
        let signer = provider
            .key_provider
            .load_private_key(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.to_vec())))
            .unwrap();
        // `CertifiedKey::new` does not check that the key matches the
        // certificate, which the mismatched case relies on.
        let certified = Arc::new(CertifiedKey::new(
            vec![CertificateDer::from(
                include_bytes!("testdata/cert.der").to_vec(),
            )],
            signer,
        ));
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(Fixed(certified)));
        Arc::new(config)
    }

    /// Serve HTTPS on the IPv6 loopback `[::1]`, or `None` where the host
    /// has no IPv6.
    pub(crate) fn https_ipv6(routes: Vec<Route>) -> Option<Self> {
        let listener = TcpListener::bind("[::1]:0").ok()?;
        let tls = Self::https_config(Tls::default());
        Some(Self::serve_on(listener, fixed(routes), Some(tls)))
    }

    fn start(handler: Handler, tls: Option<Arc<rustls::ServerConfig>>) -> Self {
        Self::serve_on(TcpListener::bind("127.0.0.1:0").unwrap(), handler, tls)
    }

    fn serve_on(
        listener: TcpListener,
        handler: Handler,
        tls: Option<Arc<rustls::ServerConfig>>,
    ) -> Self {
        let address = listener.local_addr().unwrap().ip();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let secure = tls.is_some();
        let log = Arc::new(Mutex::new(Vec::new()));
        let requests = log.clone();
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let handler = handler.clone();
                let tls = tls.clone();
                let log = requests.clone();
                thread::spawn(move || {
                    if let Some(config) = tls {
                        let Ok(connection) = rustls::ServerConnection::new(config) else {
                            return;
                        };
                        let mut stream = rustls::StreamOwned::new(connection, stream);
                        let _ = serve(&mut stream, &handler, &log);
                    } else {
                        let mut stream = stream;
                        let _ = serve(&mut stream, &handler, &log);
                    }
                });
            }
        });
        Self {
            port,
            tls: secure,
            stop,
            worker: Some(worker),
            log,
            address,
        }
    }

    /// Absolute URL for a target on this server, using `host` (for example `127.0.0.1`).
    pub(crate) fn url(&self, host: &str, target: &str) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        format!("{scheme}://{host}:{}{target}", self.port)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect((self.address, self.port));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Answer each request with the route for its exact target, or `404`.
fn fixed(routes: Vec<Route>) -> Handler {
    Arc::new(move |seen: &Seen| {
        routes
            .iter()
            .find(|route| route.target == seen.target)
            .cloned()
            .unwrap_or_else(|| Route::status(&seen.target, 404))
    })
}

fn serve(
    stream: &mut (impl Read + Write),
    handler: &Handler,
    log: &Mutex<Vec<Seen>>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(&mut *stream);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let at = Instant::now();
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let seen = Seen {
        target: request.split_whitespace().nth(1).unwrap_or("/").to_owned(),
        headers,
        at,
    };
    log.lock().unwrap().push(seen.clone());
    let route = handler(&seen);
    let mut head = format!(
        "HTTP/1.1 {} Status\r\nContent-Length: {}\r\nConnection: close\r\n",
        route.status,
        route.declared.unwrap_or(route.body.len())
    );
    for (name, value) in &route.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&route.body)?;
    stream.flush()
}
