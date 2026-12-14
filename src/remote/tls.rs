//! TLS for hosts on the Skip SSL Verification list.
//!
//! ureq's own `disable_verification` switch skips the handshake signature
//! check as well as the certificate, so it is not used. Instead,
//! [`SkipConnector`] sits in a ureq connector chain just before ureq's own
//! rustls connector. For a connection to a host that the request's
//! [`Policy`] skips, it performs the TLS handshake itself with
//! [`SignatureOnly`], which accepts any certificate but still verifies that
//! the server signed the handshake with the key in the certificate it sent.
//! Every other connection passes through untouched and ureq's connector
//! verifies it against the system trust store, so a redirect that leaves the
//! list goes back to normal checking.
//!
//! The chain uses ureq's `unversioned` transport API, which is outside ureq's
//! semver promises; `Cargo.toml` pins ureq to an exact version for that
//! reason.

use super::Policy;
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use std::{
    fmt,
    io::{Read, Write},
    sync::Arc,
};
use ureq::unversioned::{
    resolver::DefaultResolver,
    transport::{
        Buffers, ConnectProxyConnector, ConnectionDetails, Connector, Either, LazyBuffers,
        NextTimeout, RustlsConnector, TcpConnector, Transport, TransportAdapter,
    },
};

/// Build an agent whose connections to skipped hosts accept any certificate.
///
/// `config` is the agent configuration ureq would otherwise use: proxies,
/// timeouts, and the TLS settings for verified hosts all come from it.
pub(super) fn agent(
    config: ureq::config::Config,
    policy: Arc<Policy>,
    provider: Arc<CryptoProvider>,
) -> Result<ureq::Agent, String> {
    let connector =
        ().chain(ConnectProxyConnector::default())
            .chain(TcpConnector::default())
            .chain(SkipConnector::new(policy, provider, config.proxy())?)
            .chain(RustlsConnector::default());
    Ok(ureq::Agent::with_parts(
        config,
        connector,
        DefaultResolver::default(),
    ))
}

/// Accepts any server certificate but verifies handshake signatures.
///
/// Signatures are checked with the crypto provider's algorithms against the
/// public key in the certificate the server presented, so the server must
/// hold that certificate's private key. Nothing else about the certificate
/// (issuer, trust anchor, validity dates, name) is checked.
#[derive(Debug)]
pub(super) struct SignatureOnly(Arc<CryptoProvider>);

impl ServerCertVerifier for SignatureOnly {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Wraps connections to skipped hosts in TLS verified by [`SignatureOnly`].
struct SkipConnector {
    policy: Arc<Policy>,
    config: Arc<ClientConfig>,
    /// `(host, port)` of the agent's proxy, whose own connection is never skipped.
    proxy: Option<(String, u16)>,
}

impl SkipConnector {
    fn new(
        policy: Arc<Policy>,
        provider: Arc<CryptoProvider>,
        proxy: Option<&ureq::Proxy>,
    ) -> Result<Self, String> {
        let config = ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(rustls::ALL_VERSIONS)
            .map_err(|error| format!("TLS: {error}"))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(SignatureOnly(provider)))
            .with_no_client_auth();
        Ok(Self {
            policy,
            config: Arc::new(config),
            proxy: proxy.map(|proxy| (proxy.host().to_ascii_lowercase(), proxy.port())),
        })
    }
}

impl fmt::Debug for SkipConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SkipConnector")
            .field("domains", &self.policy.skip_domains)
            .finish_non_exhaustive()
    }
}

impl<In: Transport> Connector<In> for SkipConnector {
    type Out = Either<In, SkipTransport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Ok(None);
        };
        let host = details
            .uri
            .host()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        // A TLS proxy's own connection is always verified: the skip list
        // names the servers files come from, not the route to them.
        // ureq connects to a proxy with a copy of the configuration that
        // has no proxy, so that connection is recognised by its address.
        let to_proxy = details.config.proxy().is_none()
            && self.proxy.as_ref().is_some_and(|(proxy, port)| {
                *proxy == host && details.uri.port_u16().unwrap_or(443) == *port
            });
        if !details.needs_tls()
            || transport.is_tls()
            || to_proxy
            || !self.policy.skips_certificate(&host)
        {
            return Ok(Some(Either::A(transport)));
        }
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let name = ServerName::try_from(bare.to_owned())
            .map_err(|_| ureq::Error::Tls("invalid host name for TLS"))?;
        let mut connection = ClientConnection::new(self.config.clone(), name)?;
        let mut socket = TransportAdapter::new(transport.boxed(), details.current_time.clone());
        // Measured from now rather than from the TCP connect, so a skipped
        // host's handshake gets the whole connect timeout.
        socket.set_timeout(details.timeout);
        connection.complete_io(&mut socket)?;
        Ok(Some(Either::B(SkipTransport {
            buffers: LazyBuffers::new(
                details.config.input_buffer_size(),
                details.config.output_buffer_size(),
            ),
            stream: StreamOwned::new(connection, socket),
        })))
    }
}

/// A TLS connection to a skipped host.
pub(super) struct SkipTransport {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter>,
}

impl fmt::Debug for SkipTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SkipTransport").finish_non_exhaustive()
    }
}

impl Transport for SkipTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let output = &self.buffers.output()[..amount];
        self.stream.write_all(output)?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}
