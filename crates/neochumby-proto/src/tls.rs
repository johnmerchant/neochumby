//! TLS 1.3 (rustls, ring): one suite, TLS_CHACHA20_POLY1305_SHA256 with
//! X25519MLKEM768 ([`crate::pq`]), and both sides authenticated by raw
//! public keys (RFC 7250), each a pair of Ed25519 and ML-DSA-65
//! ([`crate::identity`]): post-quantum throughout. The handshake proves each
//! side holds the private half of the key it presents; whether that key is
//! one we are paired with is checked before the connection carries anything
//! else ([`Session::accept`], [`Session::connect`]). Resumption is off: a
//! resumed session would not present the client's key again. Messages are a
//! u32 big-endian length and a [`Msg`].

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{AlwaysResolvesClientRawPublicKeys, Resumption};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::AlwaysResolvesServerRawPublicKeys;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, DistinguishedName, PeerMisbehaved, ServerConfig,
    ServerConnection, SignatureScheme, StreamOwned,
};

use crate::{Identity, MAX_MSG, Msg, OLDEST, PublicKey, Stream as Transport, identity, invalid, pq};

/// One suite and one key exchange, so nobody in between can talk either
/// side down to less.
fn provider() -> Arc<CryptoProvider> {
    let mut p = pq::with_groups(vec![pq::X25519MLKEM768]);
    p.cipher_suites = vec![rustls::crypto::ring::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256];
    Arc::new(p)
}

/// Accepts any key of ours ([`crate::identity`]) whose holder signs the handshake: who it
/// belongs to is checked against the registered keys afterwards.
#[derive(Debug)]
struct AnyKey;

fn verify(
    msg: &[u8],
    spki: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, rustls::Error> {
    if dss.scheme != identity::SCHEME {
        return Err(PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme.into());
    }
    identity::verify(spki, msg, dss.signature()).map(|()| HandshakeSignatureValid::assertion())
}

impl ServerCertVerifier for AnyKey {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        identity::pin(end_entity.as_ref()).map(|_| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 is not offered".into()))
    }

    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        spki: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify(msg, spki, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![identity::SCHEME]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

impl ClientCertVerifier for AnyKey {
    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        identity::pin(end_entity.as_ref()).map(|_| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 is not offered".into()))
    }

    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        spki: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify(msg, spki, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![identity::SCHEME]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

enum Stream {
    Client(StreamOwned<ClientConnection, Box<dyn Transport>>),
    Server(StreamOwned<ServerConnection, Box<dyn Transport>>),
}

/// An open, authenticated connection.
pub struct Session {
    stream: Stream,
    peer: PublicKey,
    /// Received and not yet a whole message.
    rbuf: Vec<u8>,
    /// The protocol version agreed with the peer (crate::version).
    version: u16,
}

impl Session {
    /// The Chumby's side, its peer's key not yet checked.
    pub(crate) fn client(tcp: Box<dyn Transport>, me: &Identity) -> io::Result<Session> {
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(invalid)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyKey))
            .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(me.key.clone())));
        config.resumption = Resumption::disabled();
        let name = ServerName::try_from("neochumbyd").expect("a valid name");
        let conn = ClientConnection::new(Arc::new(config), name).map_err(invalid)?;
        let mut s = StreamOwned::new(conn, tcp);
        handshake(&mut s.conn, s.sock.as_mut(), None)?;
        let peer = finish(&s.conn)?;
        Ok(Session { stream: Stream::Client(s), peer, rbuf: Vec::new(), version: OLDEST })
    }

    /// neochumbyd's side, its peer's key not yet checked; the handshake by
    /// `deadline`, if one is given.
    pub(crate) fn server(tcp: Box<dyn Transport>, me: &Identity, deadline: Option<Instant>) -> io::Result<Session> {
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(invalid)?
            .with_client_cert_verifier(Arc::new(AnyKey))
            .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(me.key.clone())));
        config.send_tls13_tickets = 0;
        let conn = ServerConnection::new(Arc::new(config)).map_err(invalid)?;
        let mut s = StreamOwned::new(conn, tcp);
        handshake(&mut s.conn, s.sock.as_mut(), deadline)?;
        let peer = finish(&s.conn)?;
        Ok(Session { stream: Stream::Server(s), peer, rbuf: Vec::new(), version: OLDEST })
    }

    /// The other side's public key, proven in the handshake.
    pub fn peer(&self) -> &PublicKey {
        &self.peer
    }

    /// What the session runs over.
    pub fn stream(&self) -> &dyn Transport {
        match &self.stream {
            Stream::Client(s) => s.sock.as_ref(),
            Stream::Server(s) => s.sock.as_ref(),
        }
    }

    /// The protocol version agreed with the peer: [`OLDEST`] until
    /// [`crate::version`] has agreed on one.
    pub fn version(&self) -> u16 {
        self.version
    }

    pub(crate) fn set_version(&mut self, v: u16) {
        self.version = v;
    }

    /// Sends `msg`, if the agreed version has it (else
    /// [`io::ErrorKind::Unsupported`]).
    pub fn send(&mut self, msg: &Msg) -> io::Result<()> {
        crate::version::sendable(msg, self.version)?;
        self.send_body(&msg.encode()?)
    }

    /// Sends an encoded message as it is.
    pub(crate) fn send_body(&mut self, body: &[u8]) -> io::Result<()> {
        if body.len() > MAX_MSG {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "message too long"));
        }
        let mut f = Vec::with_capacity(4 + body.len());
        f.extend_from_slice(&(body.len() as u32).to_be_bytes());
        f.extend_from_slice(body);
        match &mut self.stream {
            Stream::Client(s) => s.write_all(&f).and_then(|_| s.flush()),
            Stream::Server(s) => s.write_all(&f).and_then(|_| s.flush()),
        }
    }

    pub fn recv(&mut self) -> io::Result<Msg> {
        self.stream().set_read_timeout(None)?;
        loop {
            if let Some(m) = self.take()? {
                return Ok(m);
            }
            self.fill()?;
        }
    }

    /// A message if one comes within `t`. Waiting out the time loses
    /// nothing: what came of a message meanwhile is kept for the next call.
    pub fn recv_timeout(&mut self, t: Duration) -> io::Result<Option<Msg>> {
        if let Some(m) = self.take()? {
            return Ok(Some(m));
        }
        self.stream().set_read_timeout(Some(t))?;
        match self.fill() {
            Ok(()) => self.take(),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// A whole message off the front of what has come, if there is one.
    fn take(&mut self) -> io::Result<Option<Msg>> {
        let Some(len) = self.rbuf.first_chunk::<4>() else { return Ok(None) };
        let n = u32::from_be_bytes(*len) as usize;
        if n > MAX_MSG {
            return Err(invalid("message too long"));
        }
        if self.rbuf.len() < 4 + n {
            return Ok(None);
        }
        let m = Msg::decode(&self.rbuf[4..4 + n]);
        self.rbuf.drain(..4 + n);
        m.map(Some)
    }

    /// Reads what there is (at least something) onto `rbuf`.
    fn fill(&mut self) -> io::Result<()> {
        let mut chunk = [0u8; 16384];
        let r: &mut dyn Read = match &mut self.stream {
            Stream::Client(s) => s,
            Stream::Server(s) => s,
        };
        match r.read(&mut chunk)? {
            0 => Err(io::ErrorKind::UnexpectedEof.into()),
            n => {
                self.rbuf.extend_from_slice(&chunk[..n]);
                Ok(())
            }
        }
    }
}

/// Runs the handshake to its end, by `deadline` if there is one. The
/// socket's read timeout is put back as it was.
fn handshake<D>(
    conn: &mut rustls::ConnectionCommon<D>,
    tcp: &mut dyn Transport,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let was = tcp.read_timeout()?;
    let mut io = crate::ByDeadline { tcp: &mut *tcp, deadline };
    let mut r = Ok(());
    while r.is_ok() && conn.is_handshaking() {
        r = conn.complete_io(&mut io).map(|_| ());
    }
    tcp.set_read_timeout(was)?;
    r
}

/// The peer's key, proven in this handshake.
fn finish<D>(conn: &rustls::ConnectionCommon<D>) -> io::Result<PublicKey> {
    let spki = conn.peer_certificates().and_then(|c| c.first()).ok_or_else(|| invalid("no peer key"))?;
    identity::pin(spki.as_ref()).map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::NamedGroup;
    use std::net::{TcpListener, TcpStream};

    /// neochumbyd's side of a handshake with what `client` does.
    fn server_with(client: impl FnOnce(TcpStream)) -> io::Result<Session> {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            Session::server(Box::new(l.accept().unwrap().0), &Identity::generate().unwrap(), None)
        });
        client(TcpStream::connect(at).unwrap());
        t.join().unwrap()
    }

    #[test]
    fn sessions_are_post_quantum() {
        server_with(|tcp| {
            let s = Session::client(Box::new(tcp), &Identity::generate().unwrap()).unwrap();
            let Stream::Client(c) = &s.stream else { unreachable!() };
            assert_eq!(c.conn.negotiated_key_exchange_group().unwrap().name(), NamedGroup::X25519MLKEM768);
        })
        .unwrap();
    }

    /// X25519 alone is refused, though everything else is as it should be.
    #[test]
    fn nothing_less_is_taken() {
        let r = server_with(|mut tcp| {
            let mut p = (*provider()).clone();
            p.kx_groups = vec![rustls::crypto::ring::kx_group::X25519];
            let me = Identity::generate().unwrap();
            let config = ClientConfig::builder_with_provider(Arc::new(p))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(AnyKey))
                .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(me.key.clone())));
            let name = ServerName::try_from("neochumbyd").unwrap();
            let mut conn = ClientConnection::new(Arc::new(config), name).unwrap();
            assert!(handshake(&mut conn, &mut tcp, None).is_err());
        });
        assert!(r.is_err());
    }
}
