//! Who each side is: a static key of two halves, Ed25519 and ML-DSA-65
//! (FIPS 204), whose signatures must both check. Forging one takes breaking
//! both: a quantum computer could do Ed25519 one day, and a flaw in ML-DSA,
//! or in the `ml-dsa` crate, would leave Ed25519.
//!
//! The pair is used as RFC 10073 has it, id-MLDSA65-Ed25519-SHA512, and in
//! TLS 1.3 as draft-ietf-tls-composite-mldsa has that,
//! mldsa65_ed25519_sha512: keys, signatures and secrets are ML-DSA's part,
//! then Ed25519's.
//!
//! What names a key, and is pinned, is its [`PublicKey`]: the SHA-256 of
//! its SubjectPublicKeyInfo, as the whole is 2 KB.

use std::io;
use std::sync::Arc;

use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa65, Seed, Signature, SigningKey, VerifyingKey};
use ring::digest::{SHA256, SHA512, digest};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use rustls::pki_types::{CertificateDer, SubjectPublicKeyInfoDer};
use rustls::sign::{CertifiedKey, Signer};
use rustls::{CertificateError, Error, SignatureAlgorithm, SignatureScheme};

use crate::{PublicKey, hex, invalid, unhex};

/// mldsa65_ed25519_sha512, in TLS.
pub(crate) const SCHEME: SignatureScheme = SignatureScheme::Unknown(0x0a0a);

/// The SubjectPublicKeyInfo of an id-MLDSA65-Ed25519-SHA512 key
/// (1.3.6.1.5.5.7.6.48): this, then the key.
const SPKI: [u8; 21] = [
    0x30, 0x82, 0x07, 0xd1, 0x30, 0x0a, 0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x06, 0x30, 0x03, 0x82, 0x07,
    0xc1, 0x00,
];
const ML_DSA_KEY: usize = 1952;
const ED25519_KEY: usize = 32;
const ML_DSA_SIGNATURE: usize = 3309;
const ED25519_SIGNATURE: usize = 64;
/// Each half's secret is a seed this long.
const SEED: usize = 32;

const LABEL: &[u8] = b"COMPSIG-MLDSA65-Ed25519-SHA512";

/// What both halves sign for `msg` (M', RFC 10073, 2.2), with no context.
fn representative(msg: &[u8]) -> Vec<u8> {
    [b"CompositeAlgorithmSignatures2025", LABEL, &[0], digest(&SHA512, msg).as_ref()].concat()
}

/// Our static key.
pub struct Identity {
    secret: [u8; 2 * SEED],
    public: PublicKey,
    pub(crate) key: Arc<CertifiedKey>,
}

impl Identity {
    pub fn generate() -> io::Result<Identity> {
        let mut secret = [0; 2 * SEED];
        SystemRandom::new().fill(&mut secret).map_err(|_| invalid("no randomness"))?;
        Identity::new(secret)
    }

    /// From what [`Identity::secret`] wrote.
    pub fn from_secret(s: &str) -> io::Result<Identity> {
        let secret = unhex(s)?;
        Identity::new(secret.try_into().map_err(|_| {
            invalid("not a neochumby key, or one from before they were post-quantum: remove it, and pair again")
        })?)
    }

    /// The private key, for keeping (hex: ML-DSA's seed, then Ed25519's).
    pub fn secret(&self) -> String {
        hex(&self.secret)
    }

    pub fn public(&self) -> PublicKey {
        self.public
    }

    fn new(secret: [u8; 2 * SEED]) -> io::Result<Identity> {
        let pair = Pair::new(&secret)?;
        let spki = CertificateDer::from(pair.spki.clone());
        let public = pin(&spki).map_err(invalid)?;
        Ok(Identity { secret, public, key: Arc::new(CertifiedKey::new(vec![spki], Arc::new(Shared(Arc::new(pair))))) })
    }
}

/// What names the key in a SubjectPublicKeyInfo, if it is a key of ours.
pub(crate) fn pin(spki: &[u8]) -> Result<PublicKey, Error> {
    halves(spki)?;
    Ok(PublicKey::new(digest(&SHA256, spki).as_ref().try_into().expect("32 bytes")))
}

/// The ML-DSA and Ed25519 keys in a SubjectPublicKeyInfo.
fn halves(spki: &[u8]) -> Result<(&[u8], &[u8]), Error> {
    match spki.strip_prefix(&SPKI) {
        Some(k) if k.len() == ML_DSA_KEY + ED25519_KEY => Ok(k.split_at(ML_DSA_KEY)),
        _ => Err(Error::InvalidCertificate(CertificateError::BadEncoding)),
    }
}

/// Whether `sig` is `msg`'s by the key in `spki`: both halves of it.
pub(crate) fn verify(spki: &[u8], msg: &[u8], sig: &[u8]) -> Result<(), Error> {
    let bad = || Error::InvalidCertificate(CertificateError::BadSignature);
    let (ml_dsa, ed25519) = halves(spki)?;
    if sig.len() != ML_DSA_SIGNATURE + ED25519_SIGNATURE {
        return Err(bad());
    }
    let (ml_dsa_sig, ed25519_sig) = sig.split_at(ML_DSA_SIGNATURE);
    let m = representative(msg);
    UnparsedPublicKey::new(&ED25519, ed25519).verify(&m, ed25519_sig).map_err(|_| bad())?;
    let key = EncodedVerifyingKey::<MlDsa65>::try_from(ml_dsa).map_err(|_| bad())?;
    let ml_dsa_sig = EncodedSignature::<MlDsa65>::try_from(ml_dsa_sig).map_err(|_| bad())?;
    let ml_dsa_sig = Signature::decode(&ml_dsa_sig).ok_or_else(bad)?;
    match VerifyingKey::<MlDsa65>::decode(&key).verify_with_context(&m, LABEL, &ml_dsa_sig) {
        true => Ok(()),
        false => Err(bad()),
    }
}

/// Both halves of a private key, as rustls signs with it.
struct Pair {
    ml_dsa: SigningKey<MlDsa65>,
    ed25519: Ed25519KeyPair,
    spki: Vec<u8>,
}

impl Pair {
    fn new(secret: &[u8; 2 * SEED]) -> io::Result<Pair> {
        let (ml_dsa, ed25519) = secret.split_at(SEED);
        let ml_dsa = SigningKey::<MlDsa65>::from_seed(&Seed::try_from(ml_dsa).expect("32 bytes"));
        let ed25519 = Ed25519KeyPair::from_seed_unchecked(ed25519).map_err(invalid)?;
        let spki = [&SPKI[..], &ml_dsa.expanded_key().verifying_key().encode(), ed25519.public_key().as_ref()].concat();
        Ok(Pair { ml_dsa, ed25519, spki })
    }

    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, Error> {
        let m = representative(msg);
        let ml_dsa = self
            .ml_dsa
            .expanded_key()
            .sign_deterministic(&m, LABEL)
            .map_err(|_| Error::General("ML-DSA signing failed".into()))?;
        Ok([&ml_dsa.encode()[..], self.ed25519.sign(&m).as_ref()].concat())
    }
}

/// Nothing of the secrets.
impl std::fmt::Debug for Pair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pair")
    }
}

/// The pair as rustls takes it: a key, and the signer it chooses.
#[derive(Clone, Debug)]
struct Shared(Arc<Pair>);

impl rustls::sign::SigningKey for Shared {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        offered.contains(&SCHEME).then(|| Box::new(self.clone()) as Box<dyn Signer>)
    }

    fn public_key(&self) -> Option<SubjectPublicKeyInfoDer<'_>> {
        Some(SubjectPublicKeyInfoDer::from(&self.0.spki[..]))
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::Unknown(0x0a)
    }
}

impl Signer for Shared {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, Error> {
        self.0.sign(msg)
    }

    fn scheme(&self) -> SignatureScheme {
        SCHEME
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 10073's vector for this pair: its secret key, public key and
    /// signature.
    fn vector() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let text = include_str!("identity/rfc10073.txt");
        let text = text.split_once('\n').unwrap().1;
        let mut parts = text.split("\n\n").map(|p| unhex(&p.replace('\n', "")).unwrap());
        (parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap())
    }
    const MESSAGE: &[u8] = b"The quick brown fox jumps over the lazy dog.";

    #[test]
    fn as_the_rfc_has_it() {
        let (sk, pk, sig) = vector();
        let spki = [&SPKI[..], &pk].concat();
        let ours = Pair::new(&sk.try_into().unwrap()).unwrap();
        assert_eq!(ours.spki, spki);
        verify(&spki, MESSAGE, &sig).unwrap();
        verify(&spki, MESSAGE, &ours.sign(MESSAGE).unwrap()).unwrap();
        assert!(verify(&spki, b"another message", &sig).is_err());
    }

    /// A signature good in one half only is refused, whichever half.
    #[test]
    fn both_halves_must_check() {
        let (a, b) = (Pair::new(&[1; 64]).unwrap(), Pair::new(&[2; 64]).unwrap());
        let (sa, sb) = (a.sign(b"m").unwrap(), b.sign(b"m").unwrap());
        verify(&a.spki, b"m", &sa).unwrap();
        let (ml_dsa, ed25519) = (ML_DSA_SIGNATURE, ML_DSA_SIGNATURE);
        assert!(verify(&a.spki, b"m", &[&sa[..ml_dsa], &sb[ed25519..]].concat()).is_err());
        assert!(verify(&a.spki, b"m", &[&sb[..ml_dsa], &sa[ed25519..]].concat()).is_err());
        for bad in [&sa[..ml_dsa], &sa[ml_dsa..], &[], &[&sa[..], &[0]].concat()] {
            assert!(verify(&a.spki, b"m", bad).is_err());
        }
    }

    #[test]
    fn a_pin_names_the_whole_key() {
        let secret = |ml_dsa: u8, ed25519: u8| [[ml_dsa; 32], [ed25519; 32]].concat().try_into().unwrap();
        let public = |m, e| Identity::new(secret(m, e)).unwrap().public();
        assert_eq!(public(1, 2), public(1, 2));
        assert_ne!(public(1, 2), public(1, 3));
        assert_ne!(public(1, 2), public(3, 2));
        assert!(pin(&[0; 2005]).is_err());
        assert!(pin(&[]).is_err());
    }

    /// A key file from before (Ed25519's PKCS#8) says what to do.
    #[test]
    fn an_older_key_is_refused() {
        let e = Identity::from_secret(&"30".repeat(83)).err().unwrap();
        assert!(e.to_string().contains("pair again"), "{e}");
    }
}
