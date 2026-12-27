//! What a name, a key and a digest are, checked where they come in: code
//! that has one needn't check it again.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{hex, unhex};

/// The longest [`Name`].
pub const MAX_NAME: usize = 32;

/// A Chumby's name, as it is registered and as its AirPlay receiver is
/// called, or an app's (its directory in the tree): 1 to [`MAX_NAME`] of
/// a-z, 0-9, '_' and '-'. So it is also a safe file name, and one word of
/// any of the text formats.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Name(String);

/// Not a [`Name`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadName;

impl fmt::Display for BadName {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "a name is 1-{MAX_NAME} of a-z, 0-9, _ and -")
    }
}

impl std::error::Error for BadName {}

/// Whether `s` is a [`Name`].
pub fn valid_name(s: &str) -> bool {
    (1..=MAX_NAME).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

impl Name {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Name {
    type Error = BadName;
    fn try_from(s: String) -> Result<Name, BadName> {
        if valid_name(&s) { Ok(Name(s)) } else { Err(BadName) }
    }
}

impl FromStr for Name {
    type Err = BadName;
    fn from_str(s: &str) -> Result<Name, BadName> {
        Name::try_from(s.to_string())
    }
}

impl From<Name> for String {
    fn from(n: Name) -> String {
        n.0
    }
}

impl std::ops::Deref for Name {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for Name {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl AsRef<std::path::Path> for Name {
    fn as_ref(&self) -> &std::path::Path {
        self.0.as_ref()
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.pad(&self.0)
    }
}

impl PartialEq<str> for Name {
    fn eq(&self, s: &str) -> bool {
        self.0 == s
    }
}

impl PartialEq<&str> for Name {
    fn eq(&self, s: &&str) -> bool {
        self.0 == *s
    }
}

/// Not 64 lower-case hex digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadHash(&'static str);

impl fmt::Display for BadHash {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "not {}: 64 of 0-9 and a-f", self.0)
    }
}

impl std::error::Error for BadHash {}

/// 32 bytes that mean one thing, written as 64 lower-case hex digits and
/// read only so.
macro_rules! hash {
    ($(#[$doc:meta])* $name:ident, $what:literal) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name([u8; 32]);

        impl $name {
            pub const fn new(bytes: [u8; 32]) -> $name {
                $name(bytes)
            }

            pub fn as_bytes(&self) -> &[u8; 32] {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str(&hex(&self.0))
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({})"), self)
            }
        }

        impl FromStr for $name {
            type Err = BadHash;
            fn from_str(s: &str) -> Result<$name, BadHash> {
                let digits = s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
                let bytes = digits.then(|| unhex(s).ok()?.try_into().ok()).flatten();
                bytes.map($name).ok_or(BadHash($what))
            }
        }
    };
}

hash! {
    /// What names an [`Identity`](crate::Identity)'s public key: the
    /// SHA-256 of its SubjectPublicKeyInfo.
    PublicKey, "a public key"
}
hash! {
    /// A file's or a manifest's SHA-256.
    Sha256, "a SHA-256"
}

impl Sha256 {
    /// The digest of `data`.
    #[cfg(not(target_family = "wasm"))]
    pub fn of(data: &[u8]) -> Sha256 {
        ring::digest::digest(&ring::digest::SHA256, data).into()
    }
}

#[cfg(not(target_family = "wasm"))]
impl From<ring::digest::Digest> for Sha256 {
    /// A finished SHA-256: any other algorithm's is another length.
    fn from(d: ring::digest::Digest) -> Sha256 {
        Sha256(d.as_ref().try_into().expect("a SHA-256's 32 bytes"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::{decode, encode};

    #[test]
    fn names() {
        for good in ["a", "kitchen_chumby", "my-radio", "0", &"x".repeat(32)] {
            assert_eq!(good.parse::<Name>().unwrap(), *good);
        }
        for bad in ["", "Kitchen", "a b", "a/b", "..", "é", "a\n", &"x".repeat(33)] {
            assert_eq!(bad.parse::<Name>(), Err(BadName), "{bad:?}");
        }
    }

    /// serde's way in checks too.
    #[test]
    fn a_name_that_isnt_one_doesnt_deserialize() {
        let n: Name = "den".parse().unwrap();
        assert_eq!(encode(&n).unwrap(), b"\x03den");
        assert_eq!(decode::<Name>(b"\x03den").unwrap(), n);
        assert!(decode::<Name>(b"\x03../").is_err());
    }

    #[test]
    fn hashes() {
        let h = Sha256::of(b"");
        assert_eq!(h.to_string(), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(h.to_string().parse::<Sha256>().unwrap(), h);
        let s = h.to_string();
        for bad in
            ["", &s[1..], &s.to_uppercase(), &format!("{s}0"), &format!(" {}", &s[1..]), &format!("+{}", &s[1..])]
        {
            assert!(bad.parse::<Sha256>().is_err(), "{bad:?}");
            assert!(bad.parse::<PublicKey>().is_err(), "{bad:?}");
        }
    }
}
