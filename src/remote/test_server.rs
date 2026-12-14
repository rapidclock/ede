//! A minimal scripted HTTP/1.1 server for remote-file tests.
//!
//! Each [`Route`] answers one exact request target (path and query) with a
//! fixed status, headers, and body. Unknown targets get `404`. Every response
//! closes its connection. [`Server::https`] wraps the same server in TLS with
//! a self-signed certificate for `localhost`/`127.0.0.1`, which the system
//! trust store must reject.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

/// One scripted response.
#[derive(Clone)]
pub(crate) struct Route {
    pub target: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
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
        }
    }

    /// A redirect with the given status and `Location`.
    pub(crate) fn redirect(target: &str, status: u16, location: &str) -> Self {
        Self {
            target: target.into(),
            status,
            headers: vec![("Location".into(), location.into())],
            body: Vec::new(),
        }
    }

    /// Any other status with an empty body.
    pub(crate) fn status(target: &str, status: u16) -> Self {
        Self {
            target: target.into(),
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}

/// A running server; dropping it stops the accept loop.
pub(crate) struct Server {
    pub port: u16,
    tls: bool,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    /// Serve plain HTTP on an ephemeral loopback port.
    pub(crate) fn http(routes: Vec<Route>) -> Self {
        Self::start(routes, None)
    }

    /// Serve HTTPS with the bundled self-signed test certificate.
    pub(crate) fn https(routes: Vec<Route>) -> Self {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(
                include_bytes!("testdata/cert.der").to_vec(),
            )],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                include_bytes!("testdata/key.der").to_vec(),
            )),
        )
        .unwrap();
        Self::start(routes, Some(Arc::new(config)))
    }

    fn start(routes: Vec<Route>, tls: Option<Arc<rustls::ServerConfig>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let secure = tls.is_some();
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let routes = routes.clone();
                let tls = tls.clone();
                thread::spawn(move || {
                    if let Some(config) = tls {
                        let Ok(connection) = rustls::ServerConnection::new(config) else {
                            return;
                        };
                        let mut stream = rustls::StreamOwned::new(connection, stream);
                        let _ = serve(&mut stream, &routes);
                    } else {
                        let mut stream = stream;
                        let _ = serve(&mut stream, &routes);
                    }
                });
            }
        });
        Self {
            port,
            tls: secure,
            stop,
            worker: Some(worker),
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
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn serve(stream: &mut (impl Read + Write), routes: &[Route]) -> std::io::Result<()> {
    let mut reader = BufReader::new(&mut *stream);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let target = request.split_whitespace().nth(1).unwrap_or("/");
    let route = routes
        .iter()
        .find(|route| route.target == target)
        .cloned()
        .unwrap_or_else(|| Route::status(target, 404));
    let mut head = format!(
        "HTTP/1.1 {} Status\r\nContent-Length: {}\r\nConnection: close\r\n",
        route.status,
        route.body.len()
    );
    for (name, value) in &route.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&route.body)?;
    stream.flush()
}
