//! Post-quantum key exchange for TLS 1.3: [`X25519MLKEM768`], and the
//! providers that offer it.
//!
//! What a quantum computer may one day do is work out the keys of a
//! connection recorded today, if they came from X25519 alone. This group
//! is a hybrid: the connection's secret comes from X25519 (ring's) and from
//! ML-KEM-768 (FIPS 203; the `ml-kem` crate, pure Rust, so it builds for
//! the Chumby), and stays secret while either of them holds.
//!
//! Who each side is rests on Ed25519 signatures still. Those a quantum
//! computer could forge only once there is one, while the connection is
//! being made: nothing recorded before then is given away.

use std::sync::Arc;

use ml_kem::kem::{Decapsulate, Encapsulate, Generate, KeyExport};
use ml_kem::ml_kem_768::{Ciphertext, DecapsulationKey, EncapsulationKey};
use rustls::crypto::ring::kx_group::{SECP256R1, SECP384R1, X25519};
use rustls::crypto::{ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, SharedSecret, SupportedKxGroup};
use rustls::ffdhe_groups::FfdheGroup;
use rustls::{Error, NamedGroup, PeerMisbehaved, ProtocolVersion};

/// An ML-KEM-768 encapsulation key: the client's share is one of these,
/// then its X25519 key.
const ENCAPSULATION_KEY: usize = 1184;
/// An ML-KEM-768 ciphertext: the server's share is one of these, then its
/// X25519 key.
const CIPHERTEXT: usize = 1088;
const X25519_KEY: usize = 32;

/// X25519MLKEM768 (0x11ec), as draft-ietf-tls-ecdhe-mlkem has it: shares and
/// secrets are ML-KEM's part, then X25519's.
pub static X25519MLKEM768: &dyn SupportedKxGroup = &Hybrid;

/// For HTTPS to servers of other people's (crates.io, say): the hybrid
/// first, then the groups a server without it has.
pub fn https_provider() -> Arc<CryptoProvider> {
    Arc::new(with_groups(vec![X25519MLKEM768, X25519, SECP256R1, SECP384R1]))
}

/// ring's provider, with these key exchanges in place of its own.
pub(crate) fn with_groups(kx_groups: Vec<&'static dyn SupportedKxGroup>) -> CryptoProvider {
    // Deprecated for having no post-quantum key exchange, which is what is
    // replaced here.
    #[allow(deprecated)]
    let ring = rustls::crypto::ring::default_provider();
    CryptoProvider { kx_groups, ..ring }
}

#[derive(Debug)]
struct Hybrid;

/// A share in its two parts, if it is as long as they are.
fn split(share: &[u8], pq: usize) -> Result<(&[u8], &[u8]), Error> {
    if share.len() != pq + X25519_KEY {
        return Err(PeerMisbehaved::InvalidKeyShare.into());
    }
    Ok(share.split_at(pq))
}

impl SupportedKxGroup for Hybrid {
    /// The client's half.
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let x25519 = X25519.start()?;
        let ml_kem = DecapsulationKey::try_generate().map_err(|_| Error::FailedToGetRandomBytes)?;
        let share = [&ml_kem.encapsulation_key().to_bytes()[..], x25519.pub_key()].concat();
        Ok(Box::new(Started { x25519, ml_kem, share }))
    }

    /// The server's half: a KEM's answer depends on the client's share.
    fn start_and_complete(&self, client: &[u8]) -> Result<CompletedKeyExchange, Error> {
        let bad = |_| Error::from(PeerMisbehaved::InvalidKeyShare);
        let (key, point) = split(client, ENCAPSULATION_KEY)?;
        // Refuses a key that isn't reduced, as FIPS 203 (7.2) has it.
        let key = EncapsulationKey::new(key.try_into().map_err(bad)?)
            .map_err(|_| Error::from(PeerMisbehaved::InvalidKeyShare))?;
        let x25519 = X25519.start_and_complete(point)?;
        let (ciphertext, secret) = key.encapsulate();
        Ok(CompletedKeyExchange {
            group: self.name(),
            pub_key: [&ciphertext[..], &x25519.pub_key].concat(),
            secret: join(&secret, &x25519.secret),
        })
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

/// The client's keys, until the server's share comes.
struct Started {
    x25519: Box<dyn ActiveKeyExchange>,
    ml_kem: DecapsulationKey,
    share: Vec<u8>,
}

impl ActiveKeyExchange for Started {
    fn complete(self: Box<Self>, server: &[u8]) -> Result<SharedSecret, Error> {
        let (ciphertext, point) = split(server, CIPHERTEXT)?;
        let ciphertext = Ciphertext::try_from(ciphertext).map_err(|_| Error::from(PeerMisbehaved::InvalidKeyShare))?;
        let x25519 = self.x25519.complete(point)?;
        Ok(join(&self.ml_kem.decapsulate(&ciphertext), &x25519))
    }

    fn pub_key(&self) -> &[u8] {
        &self.share
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}

fn join(ml_kem: &[u8], x25519: &SharedSecret) -> SharedSecret {
    SharedSecret::from([ml_kem, x25519.secret_bytes()].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_agree() {
        let client = X25519MLKEM768.start().unwrap();
        assert_eq!(client.pub_key().len(), 1216);
        let server = X25519MLKEM768.start_and_complete(client.pub_key()).unwrap();
        assert_eq!(server.group, NamedGroup::X25519MLKEM768);
        assert_eq!(server.pub_key.len(), 1120);
        let secret = client.complete(&server.pub_key).unwrap();
        assert_eq!(secret.secret_bytes(), server.secret.secret_bytes());
        assert_eq!(secret.secret_bytes().len(), 64);
    }

    /// Each half counts: a change to either part of the server's share
    /// gives another secret, or an error.
    #[test]
    fn either_half_changed_changes_the_secret() {
        for at in [0, CIPHERTEXT] {
            let client = X25519MLKEM768.start().unwrap();
            let mut server = X25519MLKEM768.start_and_complete(client.pub_key()).unwrap();
            server.pub_key[at] ^= 1;
            if let Ok(s) = client.complete(&server.pub_key) {
                assert_ne!(s.secret_bytes(), server.secret.secret_bytes(), "byte {at}");
            }
        }
    }

    #[test]
    fn bad_shares_are_refused() {
        let good = X25519MLKEM768.start().unwrap().pub_key().to_vec();
        assert!(X25519MLKEM768.start_and_complete(&good[..good.len() - 1]).is_err());
        assert!(X25519MLKEM768.start_and_complete(&[&good[..], &[0]].concat()).is_err());
        assert!(X25519MLKEM768.start_and_complete(&[]).is_err());
        // Coefficients of 4095, past ML-KEM's modulus (3329).
        let unreduced = [&[0xff; ENCAPSULATION_KEY][..], &good[ENCAPSULATION_KEY..]].concat();
        assert!(X25519MLKEM768.start_and_complete(&unreduced).is_err());
        // An X25519 point of small order.
        let zero = [&good[..ENCAPSULATION_KEY], &[0; X25519_KEY]].concat();
        assert!(X25519MLKEM768.start_and_complete(&zero).is_err());
        assert!(X25519MLKEM768.start().unwrap().complete(&[0; 32]).is_err());
    }
}
