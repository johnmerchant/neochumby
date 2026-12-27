//! GET APPS: what a Chumby's catalog app (apps/catalog) and its
//! neochumbyd say to each other (docs/proposals/0003-wasm-apps.md).
//!
//! The app's companion is neochumbyd itself (`companion =
//! "neochumbyd:catalog"` in its manifest): neochumbyd answers from the
//! catalog's cache, which it keeps fresh once a day, and from its tree.
//! The Chumby never reaches crates.io or GitHub, and never installs on its
//! own say: an [`Ask::Install`] or [`Ask::Remove`] becomes a request that
//! waits, under a short code, for the owner's approval on the server
//! (`neochumbyd approve CODE`), but for an update that asks for nothing
//! new.
//!
//! Each message is one frame of [`Catalog`]'s channel
//! (crate::channel), so each must encode to at most a frame: the listing
//! comes a page at a time ([`Ask::List`]), and its texts are cut short
//! ([`MAX_DESCRIPTION`]).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::Name;
use crate::channel::Channel;
use crate::manifest::{Access, Word};

/// The channel: [`Ask`] to neochumbyd, [`Answer`] back.
pub struct Catalog;

impl Channel for Catalog {
    type ToCompanion = Ask;
    type ToApp = Answer;
}

/// The value of `companion` that names neochumbyd's own catalog, in
/// place of a program of the app's.
pub const COMPANION: &str = "neochumbyd:catalog";
/// The most apps in one [`Answer::Page`].
pub const PAGE: u32 = 32;
/// The most characters of a description sent.
pub const MAX_DESCRIPTION: usize = 160;

/// A catalog app's crate, `neochumby-<app>`, where `<app>` is its directory
/// in the tree once installed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Krate(Name);

impl Krate {
    /// What its name starts with.
    pub const PREFIX: &str = "neochumby-";

    /// Its directory in the tree's apps/.
    pub fn app(&self) -> &Name {
        &self.0
    }
}

impl FromStr for Krate {
    type Err = String;
    fn from_str(s: &str) -> Result<Krate, String> {
        // crates.io takes '-' and '_' for the same name.
        s.strip_prefix(Krate::PREFIX)
            .filter(|app| !app.contains('_'))
            .and_then(|app| app.parse().ok())
            .map(Krate)
            .ok_or_else(|| format!("{s}: a catalog app's crate is {}<name>, its name a-z, 0-9 and -", Krate::PREFIX))
    }
}

impl TryFrom<String> for Krate {
    type Error = String;
    fn try_from(s: String) -> Result<Krate, String> {
        s.parse()
    }
}

impl From<Krate> for String {
    fn from(k: Krate) -> String {
        k.to_string()
    }
}

impl fmt::Display for Krate {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}{}", Krate::PREFIX, self.0)
    }
}

/// A crate's version, as crates.io writes one (`1.2.0-beta.1`): a digit,
/// then letters, digits, `.`, `-` and `+`, so also a safe part of a path
/// or a URL.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Version(String);

impl Version {
    /// The longest.
    pub const MAX: usize = 64;

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Version {
    type Error = String;
    fn try_from(s: String) -> Result<Version, String> {
        let ok = s.len() <= Version::MAX
            && s.starts_with(|c: char| c.is_ascii_digit())
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b));
        if ok { Ok(Version(s)) } else { Err(format!("{s}: not a version")) }
    }
}

impl FromStr for Version {
    type Err = String;
    fn from_str(s: &str) -> Result<Version, String> {
        s.to_string().try_into()
    }
}

impl From<Version> for String {
    fn from(v: Version) -> String {
        v.0
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One version of a catalog app, all there is to say which it is; written
/// `neochumby-weather@1.2.0`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Release {
    pub krate: Krate,
    pub version: Version,
}

impl Release {
    /// Its directory in the tree's apps/.
    pub fn app(&self) -> &Name {
        self.krate.app()
    }
}

impl FromStr for Release {
    type Err = String;
    fn from_str(s: &str) -> Result<Release, String> {
        let (krate, version) = s.split_once('@').ok_or_else(|| format!("{s}: not NAME@VERSION"))?;
        Ok(Release { krate: krate.parse()?, version: version.parse()? })
    }
}

impl fmt::Display for Release {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}@{}", self.krate, self.version)
    }
}

/// The app, to neochumbyd.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ask {
    /// The catalog's apps from `from` on, at most [`PAGE`], best first.
    List { from: u32 },
    /// One app's details: what it asks for, its size, how it would run.
    /// Looked up on the server if it hasn't been yet.
    Details(Release),
    /// Install this version, whose access and companion's hosts the owner
    /// has approved on the Chumby, exactly these. neochumbyd answers
    /// [`Answer::Waiting`] once it has checked it, then waits for the owner
    /// on the server.
    Install { release: Release, access: Access, network: Vec<String> },
    /// Remove the installed catalog app `app`; it too waits for the owner.
    Remove { app: Name },
    /// Take back the request waiting.
    Cancel,
}

/// neochumbyd, to the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    /// Part of the listing, answering [`Ask::List`].
    Page(Page),
    /// Answering [`Ask::Details`].
    Details(Box<Details>),
    /// The request is made: the owner approves it on the server with
    /// `neochumbyd approve CODE`, or it goes after `minutes`.
    Waiting { code: String, minutes: u16 },
    /// A step of the install, once approved, as a few words.
    Progress(String),
    /// Installed: in the tree as apps/<app>. `home` is the order the
    /// app list shows the tree's apps in (by directory), for saying where.
    /// `restarts`: always false now: its next sync brings the app, which
    /// the next restart runs. Kept so that the message's shape doesn't change.
    Installed { app: Name, title: String, home: Vec<Name>, restarts: bool },
    /// Removed from the tree.
    Removed { app: Name },
    /// Refused or failed, and why, in a sentence. The owner refusing, or
    /// the request lapsing, is one of these too.
    Failed(String),
}

/// A page of the catalog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    /// When neochumbyd last fetched the catalog, in seconds since 1970;
    /// 0 if it never has.
    pub fetched_at: u64,
    /// How many apps it has in all.
    pub total: u32,
    /// The first app's place in the whole.
    pub from: u32,
    pub apps: Vec<Listing>,
    /// The catalog apps in the tree, with the first page only.
    pub installed: Vec<Installed>,
    /// Whether apps installed now run compiled: false if the server has no
    /// wamrc, so they would be interpreted, and slow.
    pub compiles: bool,
}

/// One app in the listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    /// Its newest version.
    pub release: Release,
    /// Its title, once the server has looked it up; else empty.
    pub title: String,
    /// Its owners on crates.io, once looked up; else empty.
    pub publisher: String,
    /// Cut to [`MAX_DESCRIPTION`] characters.
    pub description: String,
    pub downloads: u64,
    pub recent_downloads: u64,
    pub stars: Option<u64>,
    pub standing: Standing,
}

/// What a listing says of whether an app can be installed: its
/// [`Verdict`], without the reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Standing {
    /// The server hasn't looked it up yet.
    NotLookedUp,
    Signed,
    Unsigned,
    Refused,
}

/// Whether an app can be installed: only one that is signed, and that
/// nothing else stops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    /// It can: its modules' attestations verified, as built by `workflow`
    /// (`.github/workflows/release.yml@refs/tags/v1.2.0`) in its
    /// repository.
    Signed { workflow: String },
    /// It can't, as it isn't signed, or its signature couldn't be checked,
    /// and why. Its author may sign it yet.
    Unsigned { why: String },
    /// It can't, signed or not, and why.
    Refused {
        why: String,
        /// What it asks for that a catalog app never gets: words of
        /// `access` ([`Word::never_for_catalog`]), or what isn't one.
        asks: Vec<String>,
    },
}

impl Verdict {
    pub fn standing(&self) -> Standing {
        match self {
            Verdict::Signed { .. } => Standing::Signed,
            Verdict::Unsigned { .. } => Standing::Unsigned,
            Verdict::Refused { .. } => Standing::Refused,
        }
    }
}

/// One app's details, as found by fetching and checking it on the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Details {
    pub release: Release,
    pub verdict: Verdict,
    pub title: String,
    pub publisher: String,
    pub description: String,
    pub repository: String,
    pub downloads: u64,
    /// What it asks for that it may be granted; the rest is its verdict's.
    pub access: Access,
    /// Its companion's hosts, if it has a companion.
    pub network: Vec<String>,
    pub companion: bool,
    /// Its `.wasm`, in bytes; 0 if that isn't known.
    pub size: u64,
    /// Whether it would run compiled; else interpreted, slowly.
    pub compiled: bool,
    /// The version installed now, if any.
    pub installed: Option<Version>,
    /// For an update: what it asks for that the installed version wasn't
    /// granted.
    pub more: Vec<String>,
}

impl Details {
    /// Those of `release`, with no more said of it than `verdict`.
    pub fn new(release: Release, verdict: Verdict) -> Details {
        Details {
            release,
            verdict,
            title: String::new(),
            publisher: String::new(),
            description: String::new(),
            repository: String::new(),
            downloads: 0,
            access: Access::NONE,
            network: Vec::new(),
            companion: false,
            size: 0,
            compiled: false,
            installed: None,
            more: Vec::new(),
        }
    }

    /// Whether it can be installed: signed, and asking for nothing a
    /// catalog app never gets.
    pub fn installable(&self) -> bool {
        matches!(self.verdict, Verdict::Signed { .. }) && !self.access.words().any(Word::never_for_catalog)
    }
}

/// A catalog app in the tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub release: Release,
    pub title: String,
    pub access: Access,
}

/// `s` cut to at most `n` characters, with "..." if it was longer.
pub fn cut(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel;

    /// A full page of long listings still fits in a frame.
    #[test]
    fn a_full_page_fits_a_frame() {
        let long = "x".repeat(200);
        let longest: Release = format!("neochumby-{}@{}", "a".repeat(32), "1".repeat(Version::MAX)).parse().unwrap();
        let l = Listing {
            release: longest.clone(),
            title: "T".repeat(32),
            publisher: cut(&long, 64),
            description: cut(&long, MAX_DESCRIPTION),
            downloads: u64::MAX,
            recent_downloads: u64::MAX,
            stars: Some(u64::MAX),
            standing: Standing::Signed,
        };
        let installed = Installed { release: longest, title: "T".repeat(32), access: Word::ALL.into_iter().collect() };
        let page = Answer::Page(Page {
            fetched_at: 1,
            total: 2000,
            from: 0,
            apps: vec![l; PAGE as usize],
            installed: vec![installed; 64],
            compiles: true,
        });
        assert!(channel::encode(&page).is_ok());
    }

    #[test]
    fn a_release_is_a_catalog_crate_and_a_version() {
        let r: Release = "neochumby-weather@1.2.0-beta.1+b5".parse().unwrap();
        assert_eq!((r.app().as_str(), r.version.as_str()), ("weather", "1.2.0-beta.1+b5"));
        assert_eq!(r.to_string().parse(), Ok(r.clone()));
        assert_eq!(channel::decode::<Release>(&channel::encode(&r).unwrap()).unwrap(), r);
        for bad in [
            "neochumby-weather",
            "weather@1.0.0",
            "neochumby-@1.0.0",
            "neochumby-Weather@1.0.0",
            "neochumby-my_app@1.0.0",
            "neochumby-weather@",
            "neochumby-weather@latest",
            "neochumby-weather@1.0.0/../x",
            "neochumby-weather@1.0.0@2",
        ] {
            assert!(bad.parse::<Release>().is_err(), "{bad}");
        }
        // Nor does one come in over the wire.
        for (krate, version) in [("weather", "1.0.0"), ("neochumby-../x", "1.0.0"), ("neochumby-weather", "../1")] {
            assert!(channel::decode::<Release>(&channel::encode(&(krate, version)).unwrap()).is_err());
        }
    }

    #[test]
    fn only_what_is_signed_can_be_installed() {
        let release: Release = "neochumby-weather@1.2.0".parse().unwrap();
        let details = |v| Details::new(release.clone(), v);
        let signed = Verdict::Signed { workflow: ".github/workflows/release.yml@refs/tags/v1.2.0".into() };
        let unsigned = Verdict::Unsigned { why: "no attestation".into() };
        let refused = Verdict::Refused { why: "it asks for root".into(), asks: vec!["root".into()] };
        assert!(details(signed.clone()).installable());
        assert!(!details(unsigned.clone()).installable());
        assert!(!details(refused.clone()).installable());
        let never = Details { access: Access::NONE.with(Word::Root), ..details(signed.clone()) };
        assert!(!never.installable());
        let standings = [signed, unsigned, refused].map(|v| v.standing());
        assert_eq!(standings, [Standing::Signed, Standing::Unsigned, Standing::Refused]);
    }

    #[test]
    fn cut_short() {
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(cut("abcdef", 5), "ab...");
        assert_eq!(cut("ééééé", 4), "é...");
    }
}
