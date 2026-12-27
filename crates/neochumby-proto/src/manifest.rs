//! An app's `manifest`, in its directory in the tree: `key=value` lines,
//! one a key. One reader and one writer, for all that have to do with one:
//! neochumby-manifest makes it from the app's Cargo.toml, tools/tree and
//! neochumbyd add its compiled code's lines, and the session, the wasm
//! runner and neochumbyd each read it.
//!
//! What a key's value may be is its field's type here ([`Manifest`] has
//! them all). [`Manifest::parse`] refuses a key it doesn't know, one given
//! twice, and a value that isn't one of its key's, so that a manifest that
//! says something else than was meant is found out, not half followed.
//! [`Manifest::check`] has the rules between keys, which an app's author is
//! held to.

use std::fmt;
use std::io::{self, Read as _};
use std::num::NonZeroU16;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::catalog::Release;
use crate::{Name, Sha256, invalid};

/// The file's name, in the app's directory.
pub const FILE: &str = "manifest";
/// The most a manifest may be, in bytes.
pub const MAX_LEN: usize = 64 << 10;

/// The keys an app's author may set, in the order a manifest has them.
pub const KEYS: &[&str] = &[
    "title",
    "exec",
    "wasm",
    "color",
    "service",
    "companion",
    "server",
    "listen",
    "neochumbyd",
    "start",
    "button",
    "interrupt",
    "player",
    "transition",
    "access",
    "font",
    "tap",
    "frontend",
];

/// The fonts built into the session (neochumby::term::font).
pub const FONTS: &[&str] = &["spleen-5x8", "spleen-6x12", "spleen-8x16", "spleen-12x24", "spleen-16x32"];

/// A file in the app's own directory: a plain name, not hidden, with no
/// path to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileName(String);

impl FileName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for FileName {
    type Err = String;
    fn from_str(s: &str) -> Result<FileName, String> {
        if text(s).is_err() || s.len() > 255 || s.starts_with('.') || s.contains(['/', '\\', ':']) {
            return Err(format!("{s:?} is not the name of a file in the app's directory"));
        }
        Ok(FileName(s.into()))
    }
}

impl AsRef<Path> for FileName {
    fn as_ref(&self) -> &Path {
        self.0.as_ref()
    }
}

impl fmt::Display for FileName {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An app's color, written as six hex digits (`8c5a28`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl FromStr for Color {
    type Err = String;
    fn from_str(s: &str) -> Result<Color, String> {
        match (s.len(), crate::unhex(s).as_deref()) {
            (6, Ok(&[r, g, b])) => Ok(Color { r, g, b }),
            _ => Err(format!("{s:?} is not a color, six hex digits (8c5a28)")),
        }
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// An app's server half.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Companion {
    /// neochumbyd's own catalog ([`crate::catalog::COMPANION`]).
    Catalog,
    /// A program, or a wasm module, in the app's directory.
    File(FileName),
}

impl FromStr for Companion {
    type Err = String;
    fn from_str(s: &str) -> Result<Companion, String> {
        if s == crate::catalog::COMPANION { Ok(Companion::Catalog) } else { s.parse().map(Companion::File) }
    }
}

impl fmt::Display for Companion {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Companion::Catalog => f.write_str(crate::catalog::COMPANION),
            Companion::File(n) => n.fmt(f),
        }
    }
}

/// Whether an app needs a paired neochumbyd.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Needs {
    /// Never uses one: no `neochumbyd` line.
    #[default]
    Nothing,
    /// Uses one when the Chumby is paired with one.
    Optional,
    /// Only on a Chumby paired with one.
    Required,
}

impl FromStr for Needs {
    type Err = String;
    fn from_str(s: &str) -> Result<Needs, String> {
        match s {
            "optional" => Ok(Needs::Optional),
            "required" => Ok(Needs::Required),
            _ => Err(format!(r#"{s:?} is not "required" or "optional" (or leave it out)"#)),
        }
    }
}

/// A terminal's font.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Font {
    /// One of [`FONTS`].
    Builtin(&'static str),
    /// A PSF file (`.psf` or `.psfu`) in the app's directory.
    File(FileName),
}

impl FromStr for Font {
    type Err = String;
    fn from_str(s: &str) -> Result<Font, String> {
        if let Some(f) = FONTS.iter().find(|f| **f == s) {
            return Ok(Font::Builtin(f));
        }
        match s.parse() {
            Ok(file) if s.ends_with(".psf") || s.ends_with(".psfu") => Ok(Font::File(file)),
            _ => Err(format!("{s} is not one of {}, or a .psf or .psfu file in the app's directory", FONTS.join(", "))),
        }
    }
}

impl fmt::Display for Font {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Font::Builtin(n) => f.write_str(n),
            Font::File(n) => n.fmt(f),
        }
    }
}

/// Something an app may be given beyond its jail, by its word in `access`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Word {
    /// /dev/fb0, for its exec (in front), never its service, in place of a
    /// terminal: it draws the screen itself.
    Fb,
    /// The touchscreen and its calibration, likewise (in text mode, touches
    /// come on stdin without it).
    Touch,
    /// /dev/dsp and the speaker's handover; the mute and the volume are the
    /// session's, asked for over the request pipe.
    Speaker,
    /// The accelerometer.
    Accel,
    /// /proc, /sys and /etc, as the app's own user sees them.
    System,
    /// Internet sockets, and the names it needs to look hosts up
    /// (/etc/resolv.conf and /etc/hosts).
    Network,
    /// /dev/ptmx and /dev/pts, for a pseudo-terminal (neochumby::term).
    Terminal,
    /// The Chumby's logs, read-only: the session's, /tmp's *.log and
    /// /var/log's files.
    Logs,
    /// A directory of its own that lasts across boots (NEOCHUMBY_STORAGE),
    /// shared by its exec and service, capped at 64 KiB.
    Storage,
    /// No jail: it runs as root, as the session does.
    Root,
}

impl Word {
    pub const ALL: [Word; 10] = [
        Word::Fb,
        Word::Touch,
        Word::Speaker,
        Word::Accel,
        Word::System,
        Word::Network,
        Word::Terminal,
        Word::Logs,
        Word::Storage,
        Word::Root,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Word::Fb => "fb",
            Word::Touch => "touch",
            Word::Speaker => "speaker",
            Word::Accel => "accel",
            Word::System => "system",
            Word::Network => "network",
            Word::Terminal => "terminal",
            Word::Logs => "logs",
            Word::Storage => "storage",
            Word::Root => "root",
        }
    }

    /// Whether an app from the catalog is never given it, whatever it asks:
    /// `root` (no jail at all), `system`, `terminal`, `logs` (what the
    /// Chumby and its apps wrote, which may be anything), `storage`, and
    /// `network`, which belongs to its companion on the server.
    pub const fn never_for_catalog(self) -> bool {
        match self {
            Word::Root | Word::System | Word::Terminal | Word::Logs | Word::Storage | Word::Network => true,
            Word::Fb | Word::Touch | Word::Speaker | Word::Accel => false,
        }
    }
}

impl fmt::Display for Word {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Word {
    type Err = String;
    fn from_str(s: &str) -> Result<Word, String> {
        Word::ALL
            .into_iter()
            .find(|w| w.as_str() == s)
            .ok_or_else(|| format!("{s:?} is not one of {}", Word::ALL.map(Word::as_str).join(", ")))
    }
}

/// An app's `access`: the [`Word`]s it lists, none without the line. serde
/// has it as a list of them, each once.
#[derive(Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "Vec<Word>", into = "Vec<Word>")]
pub struct Access(u16);

impl Access {
    pub const NONE: Access = Access(0);

    const fn bit(w: Word) -> u16 {
        1 << w as u16
    }

    pub const fn has(self, w: Word) -> bool {
        self.0 & Access::bit(w) != 0
    }

    #[must_use]
    pub const fn with(self, w: Word) -> Access {
        Access(self.0 | Access::bit(w))
    }

    /// Its words that aren't in `other`.
    #[must_use]
    pub const fn without(self, other: Access) -> Access {
        Access(self.0 & !other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// With `w`, which it hasn't yet.
    fn and(self, w: Word) -> Result<Access, String> {
        if self.has(w) { Err(format!("{w} twice")) } else { Ok(self.with(w)) }
    }

    pub fn words(self) -> impl Iterator<Item = Word> {
        Word::ALL.into_iter().filter(move |w| self.has(*w))
    }

    /// What of it an app from the catalog may have.
    #[must_use]
    pub fn for_catalog(self) -> Access {
        self.words().filter(|w| !w.never_for_catalog()).collect()
    }
}

impl FromIterator<Word> for Access {
    fn from_iter<I: IntoIterator<Item = Word>>(words: I) -> Access {
        words.into_iter().fold(Access::NONE, Access::with)
    }
}

/// Comma-separated words, each once.
impl FromStr for Access {
    type Err = String;
    fn from_str(s: &str) -> Result<Access, String> {
        s.split(',').try_fold(Access::NONE, |a, w| a.and(w.parse()?))
    }
}

impl TryFrom<Vec<Word>> for Access {
    type Error = String;
    fn try_from(words: Vec<Word>) -> Result<Access, String> {
        words.into_iter().try_fold(Access::NONE, Access::and)
    }
}

impl From<Access> for Vec<Word> {
    fn from(a: Access) -> Vec<Word> {
        a.words().collect()
    }
}

impl fmt::Display for Access {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&join(self.words()))
    }
}

impl fmt::Debug for Access {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Access({self})")
    }
}

/// The compiled code beside a wasm module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aot {
    pub file: FileName,
    /// What it was compiled from and for (neochumby_wasm::aot::key), to be
    /// compared whole.
    pub key: String,
    /// The compiled file's own digest, as its compiler wrote it.
    pub sha256: Sha256,
}

/// What an app's `manifest` says. As the lines are written:
///
/// ```text
/// title=DOOM                 listed in app lists; opens `exec`
/// exec=neochumby-doom        runs full-screen, in front, when opened
/// wasm=neochumby-x.wasm      in place of exec: a WebAssembly module, run in
///                            front by the tree's neochumby-wasm, with
///                            aot=, aot-key= and aot-sha256=, all or none,
///                            for its compiled code
/// color=dc281e               its color, hex RGB
/// service=neochumby-airplay  runs in the background while neochumby does
/// companion=...              its server half, which neochumbyd runs for
///                            each Chumby, with network= the hosts a wasm
///                            one may reach
/// server=...                 its half that runs once on the server for all
///                            Chumbys, with listen= the TCP ports it may
///                            bind
/// neochumbyd=required        needs a paired neochumbyd (or `optional`: uses
///                            one when there is one; absent: never)
/// start=true                 may be the start app (see the session)
/// button=true                gets the top button while in front (games)
/// interrupt=false            no service may replace it in front (games)
/// player=true                a player: may be the default one, opened by
///                            MUSIC buttons; its service takes `pause` and
///                            `resume` (see the session)
/// transition=neochumby-wipe  animates the switch from one app to the next,
///                            when `transition=` names this app
/// access=fb,touch            what it reaches beyond its jail (Word)
/// font=spleen-8x16           its terminal's font, in text mode
/// tap=q                      what a tap types, in text mode, while the
///                            program hasn't asked for the mouse, with
///                            escapes (escape)
/// frontend=airplay           it shows another app (its service), in its
///                            place, once the owner approves
/// source=catalog             installed from the catalog: untrusted; with
///                            crate= the NAME@VERSION it came from
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub title: Option<String>,
    pub exec: Option<FileName>,
    pub wasm: Option<FileName>,
    pub aot: Option<Aot>,
    pub color: Option<Color>,
    pub service: Option<FileName>,
    pub companion: Option<Companion>,
    /// The hosts a wasm companion may reach, which the owner approved.
    pub network: Vec<String>,
    pub server: Option<FileName>,
    pub listen: Vec<NonZeroU16>,
    pub needs: Needs,
    pub start: bool,
    pub button: bool,
    pub interrupt: bool,
    pub player: bool,
    pub transition: Option<FileName>,
    pub access: Access,
    pub font: Option<Font>,
    /// The bytes themselves.
    pub tap: Vec<u8>,
    pub frontend: Option<Name>,
    /// Installed from the catalog: what it is there.
    pub catalog: Option<Release>,
}

/// An empty manifest's: nothing, and `interrupt` as it is unless said.
impl Default for Manifest {
    fn default() -> Manifest {
        Manifest {
            title: None,
            exec: None,
            wasm: None,
            aot: None,
            color: None,
            service: None,
            companion: None,
            network: Vec::new(),
            server: None,
            listen: Vec::new(),
            needs: Needs::Nothing,
            start: false,
            button: false,
            interrupt: true,
            player: false,
            transition: None,
            access: Access::NONE,
            font: None,
            tap: Vec::new(),
            frontend: None,
            catalog: None,
        }
    }
}

/// A line's value: something, with no control characters and no `=`.
fn text(s: &str) -> Result<String, String> {
    if s.is_empty() || s.contains(|c: char| c.is_control() || c == '=') {
        return Err(format!("{s:?} is not a plain value"));
    }
    Ok(s.into())
}

fn flag(s: &str) -> Result<bool, String> {
    match s {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("{s:?} is not true or false")),
    }
}

/// A DNS name, or an address: what a URL's host may be written with.
fn host(s: &str) -> Result<String, String> {
    let ok = (1..=253).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    if ok { Ok(s.into()) } else { Err(format!("{s:?} is not a host's name")) }
}

fn port(s: &str) -> Result<NonZeroU16, String> {
    let digits = s.bytes().all(|b| b.is_ascii_digit());
    s.parse().ok().filter(|_| digits).ok_or_else(|| format!("{s:?} is not a TCP port, 1 to 65535"))
}

fn list<T>(s: &str, one: impl Fn(&str) -> Result<T, String>) -> Result<Vec<T>, String> {
    s.split(',').map(one).collect()
}

fn join(items: impl IntoIterator<Item = impl fmt::Display>) -> String {
    items.into_iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")
}

impl Manifest {
    /// The manifest of the app in `dir`; [`io::ErrorKind::NotFound`] if it
    /// has none, and [`io::ErrorKind::InvalidData`] if it isn't one.
    pub fn read(dir: &Path) -> io::Result<Manifest> {
        let mut s = String::new();
        std::fs::File::open(dir.join(FILE))?.take(MAX_LEN as u64 + 1).read_to_string(&mut s)?;
        Manifest::parse(&s).map_err(invalid)
    }

    /// From its lines: Err with what is wrong with the first that is.
    pub fn parse(s: &str) -> Result<Manifest, String> {
        if s.len() > MAX_LEN {
            return Err(format!("longer than {MAX_LEN} bytes"));
        }
        let mut m = Manifest::default();
        let (mut aot, mut aot_key, mut aot_sha256) = (None, None, None);
        let (mut source, mut krate) = (false, None);
        let mut seen: Vec<&str> = Vec::new();
        for l in s.lines() {
            let (k, v) = l.split_once('=').ok_or_else(|| format!("{l:?} is not key=value"))?;
            if seen.contains(&k) {
                return Err(format!("{k}: given twice"));
            }
            seen.push(k);
            let set = match k {
                "aot" => v.parse().map(|v| aot = Some(v)),
                "aot-key" => text(v).map(|v| aot_key = Some(v)),
                "aot-sha256" => v.parse().map(|v| aot_sha256 = Some(v)).map_err(|e: crate::BadHash| e.to_string()),
                "network" => list(v, host).map(|v| m.network = v),
                "source" if v == "catalog" => {
                    source = true;
                    Ok(())
                }
                "source" => Err(format!("{v:?} is not catalog")),
                "crate" => v.parse().map(|v| krate = Some(v)),
                _ => m.set(k, v),
            };
            set.map_err(|e| format!("{k}: {e}"))?;
        }
        m.aot = match (aot, aot_key, aot_sha256) {
            (None, None, None) => None,
            (Some(file), Some(key), Some(sha256)) => Some(Aot { file, key, sha256 }),
            _ => return Err("aot, aot-key and aot-sha256 come together".into()),
        };
        if source != krate.is_some() {
            return Err("source and crate come together".into());
        }
        m.catalog = krate;
        if m.exec.is_some() && m.wasm.is_some() {
            return Err("wasm: an app's front is its exec or its wasm module, not both".into());
        }
        Ok(m)
    }

    /// Sets one of [`KEYS`], from its value as a line has it.
    pub fn set(&mut self, key: &str, v: &str) -> Result<(), String> {
        match key {
            "title" => self.title = Some(text(v)?),
            "exec" => self.exec = Some(v.parse()?),
            "wasm" => self.wasm = Some(v.parse()?),
            "color" => self.color = Some(v.parse()?),
            "service" => self.service = Some(v.parse()?),
            "companion" => self.companion = Some(v.parse()?),
            "server" => self.server = Some(v.parse()?),
            "listen" => self.listen = list(v, port)?,
            "neochumbyd" => self.needs = v.parse()?,
            "start" => self.start = flag(v)?,
            "button" => self.button = flag(v)?,
            "interrupt" => self.interrupt = flag(v)?,
            "player" => self.player = flag(v)?,
            "transition" => self.transition = Some(v.parse()?),
            "access" => self.access = v.parse()?,
            "font" => self.font = Some(v.parse()?),
            "tap" => {
                self.tap = unescape(v)?;
                if self.tap.is_empty() {
                    return Err("nothing to type; leave it out".into());
                }
            }
            "frontend" => {
                self.frontend = Some(v.parse().map_err(|e| format!("{v:?} is not an app's name ({e})"))?);
            }
            _ => return Err(format!("unknown key (known: {})", KEYS.join(", "))),
        }
        Ok(())
    }

    /// The rules between keys, for app `name`: Err with the first it
    /// breaks.
    pub fn check(&self, name: &str) -> Result<(), String> {
        let has = |w| self.access.has(w);
        let front = self.exec.is_some() || self.wasm.is_some();
        if self.exec.is_some() && self.wasm.is_some() {
            return Err("wasm: an app's front is its exec or its wasm module, not both".into());
        }
        if has(Word::Root) && self.access.words().any(|w| !matches!(w, Word::Root | Word::Fb)) {
            return Err("access: root is everything already; list it alone, or with fb".into());
        }
        if !self.listen.is_empty() && self.server.is_none() {
            return Err("listen is a server program's: set server too".into());
        }
        if self.player {
            if self.exec.is_none() {
                return Err("player: a player is opened, so it needs an exec".into());
            }
            // Jailed, it plays only through the speaker it lists (or as root).
            if !has(Word::Speaker) && !has(Word::Root) {
                return Err(r#"player: a player plays, so its access lists "speaker""#.into());
            }
        }
        for (key, given) in [("font", self.font.is_some()), ("tap", !self.tap.is_empty())] {
            if given && has(Word::Fb) {
                return Err(format!("{key}: an app with fb draws the screen itself, and has no terminal"));
            }
            if given && !front {
                return Err(format!("{key}: only an exec (or a wasm module) has a terminal"));
            }
        }
        if let Some(app) = &self.frontend {
            if !front {
                return Err("frontend: a frontend is opened in its app's place, so it needs an exec or a wasm".into());
            }
            if *app == name {
                return Err("frontend: an app is its own frontend already".into());
            }
            if self.catalog.is_some() {
                return Err("frontend: an app from the catalog is never another's frontend".into());
            }
        }
        if self.companion.is_some() && self.needs == Needs::Nothing {
            return Err(r#"companion: only a neochumbyd runs it; set neochumbyd = "required" or "optional""#.into());
        }
        Ok(())
    }

    /// The app whose service it may reach, as a frontend: the one its own
    /// manifest names, only if the owner approved it for that one
    /// (`approved`, from the session), and never for an app from the
    /// catalog, whatever its manifest names.
    pub fn service_for(&self, approved: Option<&Name>) -> Option<&Name> {
        self.frontend.as_ref().filter(|f| self.catalog.is_none() && approved == Some(*f))
    }
}

/// Its lines, as [`Manifest::parse`] reads them; none for what is as it is
/// unless said.
impl fmt::Display for Manifest {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        // Every field, so that a new one isn't forgotten here.
        let Manifest {
            title,
            exec,
            wasm,
            aot,
            color,
            service,
            companion,
            network,
            server,
            listen,
            needs,
            start,
            button,
            interrupt,
            player,
            transition,
            access,
            font,
            tap,
            frontend,
            catalog,
        } = self;
        let mut line = |k: &str, v: Option<&dyn fmt::Display>| match v {
            Some(v) => writeln!(f, "{k}={v}"),
            None => Ok(()),
        };
        fn some<T: fmt::Display>(v: &Option<T>) -> Option<&dyn fmt::Display> {
            v.as_ref().map(|v| v as _)
        }
        line("title", some(title))?;
        line("exec", some(exec))?;
        line("wasm", some(wasm))?;
        if let Some(a) = aot {
            line("aot", Some(&a.file))?;
            line("aot-key", Some(&a.key))?;
            line("aot-sha256", Some(&a.sha256))?;
        }
        line("color", some(color))?;
        line("service", some(service))?;
        line("companion", some(companion))?;
        line("network", some(&(!network.is_empty()).then(|| join(network))))?;
        line("server", some(server))?;
        line("listen", some(&(!listen.is_empty()).then(|| join(listen))))?;
        match needs {
            Needs::Nothing => {}
            Needs::Optional => line("neochumbyd", Some(&"optional"))?,
            Needs::Required => line("neochumbyd", Some(&"required"))?,
        }
        line("start", some(&start.then_some(true)))?;
        line("button", some(&button.then_some(true)))?;
        line("interrupt", some(&(!interrupt).then_some(false)))?;
        line("player", some(&player.then_some(true)))?;
        line("transition", some(transition))?;
        line("access", some(&(!access.is_empty()).then_some(*access)))?;
        line("font", some(font))?;
        line("tap", some(&(!tap.is_empty()).then(|| escape(tap))))?;
        line("frontend", some(frontend))?;
        line("source", some(&catalog.as_ref().map(|_| "catalog")))?;
        line("crate", some(catalog))
    }
}

/// `tap`'s bytes as a manifest's value: printable ASCII as it is, and \n,
/// \r, \t, \e, \\ and \xHH for the rest (and for `=`).
pub fn escape(tap: &[u8]) -> String {
    let mut out = String::new();
    for &b in tap {
        match b {
            b'\n' => out.push_str(r"\n"),
            b'\r' => out.push_str(r"\r"),
            b'\t' => out.push_str(r"\t"),
            0x1b => out.push_str(r"\e"),
            b'\\' => out.push_str(r"\\"),
            b'=' | 0..0x20 | 0x7f.. => out.push_str(&format!(r"\x{b:02x}")),
            _ => out.push(char::from(b)),
        }
    }
    out
}

/// The inverse of [`escape`]; an escape it doesn't write is an error, as is
/// a byte it would have escaped.
fn unescape(s: &str) -> Result<Vec<u8>, String> {
    let bad = || format!(r"{s:?}: its escapes are \n, \r, \t, \e, \\ and \xHH");
    let mut out = Vec::new();
    let mut rest = s.as_bytes();
    while let Some((&b, t)) = rest.split_first() {
        rest = t;
        out.push(match (b, t) {
            (b'\\', [c, t @ ..]) => {
                rest = t;
                match c {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'e' => 0x1b,
                    b'\\' => b'\\',
                    b'x' => {
                        let (h, t) = t.split_at_checked(2).ok_or_else(bad)?;
                        rest = t;
                        let h = std::str::from_utf8(h).map_err(|_| bad())?;
                        *crate::unhex(h).ok().as_deref().and_then(<[u8]>::first).ok_or_else(bad)?
                    }
                    _ => return Err(bad()),
                }
            }
            (b'\\' | b'=' | 0..0x20 | 0x7f.., _) => return Err(bad()),
            _ => b,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn every_key_round_trips() {
        let all = format!(
            "title=WEATHER é\nwasm=app.wasm\naot=app.aot\naot-key=sha256:x/wamr:1\naot-sha256={SHA}\ncolor=33669a\n\
             service=w-service\ncompanion=companion.wasm\nnetwork=api.example.com,b.example.com\nserver=w-server\n\
             listen=80,8443\nneochumbyd=required\nstart=true\nbutton=true\ninterrupt=false\nplayer=true\n\
             transition=w-wipe\naccess=fb,touch,speaker\nfont=mine.psfu\ntap=\\n\\x3d\\e[A\\\\\nfrontend=airplay\n\
             source=catalog\ncrate=neochumby-weather@1.2.0\n"
        );
        let m = Manifest::parse(&all).unwrap();
        assert_eq!(m.to_string(), all);
        assert_eq!(m.tap, b"\n=\x1b[A\\");
        assert_eq!(m.color, Some(Color { r: 0x33, g: 0x66, b: 0x9a }));
        assert_eq!(m.listen.iter().map(|p| p.get()).collect::<Vec<_>>(), [80, 8443]);
        for k in KEYS {
            assert!(*k == "exec" || all.contains(&format!("\n{k}=")) || all.starts_with(k), "{k}");
        }
        assert_eq!(Manifest::parse("").unwrap(), Manifest::default());
        assert_eq!(Manifest::default().to_string(), "");
        let m = Manifest::parse("exec=x\ncompanion=neochumbyd:catalog\ntap= \n").unwrap();
        assert_eq!((m.companion, m.tap.as_slice()), (Some(Companion::Catalog), &b" "[..]));
    }

    #[test]
    fn what_isnt_a_manifest_is_refused() {
        for bad in [
            "exec",
            "exec=",
            "exec=../x",
            "exec=/bin/sh",
            "service=.hidden",
            "companion=neochumbyd:other",
            "exec=a\nexec=b",
            "exec=a\nwasm=b.wasm",
            " exec=a",
            "daemon=x",
            "colour=8c5a28",
            "color=#8c5a28",
            "color=8c5a2",
            "color=+c5a28",
            "title=a\tb",
            "title=a=b",
            "listen=0",
            "listen=65536",
            "listen=+80",
            "listen=80,",
            "neochumbyd=yes",
            "start=yes",
            "access=",
            "access=fb, touch",
            "access=fb,fb",
            "access=screen",
            "font=spleen-7x9",
            "font=../x.psf",
            r"tap=\q",
            r"tap=\x0",
            r"tap=\",
            "tap=",
            "frontend=Air Play",
            "network=a b",
            "source=tree",
            "source=catalog",
            "crate=neochumby-weather@1.2.0",
            "source=catalog\ncrate=weather",
            "aot=x.aot",
            "aot=x.aot\naot-key=k",
            "aot=x.aot\naot-key=k\naot-sha256=ab",
        ] {
            assert!(Manifest::parse(bad).is_err(), "{bad:?}");
        }
        assert!(Manifest::parse(&"\n".repeat(MAX_LEN + 1)).unwrap_err().contains("longer"));
    }

    #[test]
    fn a_service_needs_the_manifest_and_the_owner_and_no_catalog() {
        let (airplay, radio): (Name, Name) = ("airplay".parse().unwrap(), "radio".parse().unwrap());
        let m = Manifest::parse("wasm=x.wasm\nfrontend=airplay\n").unwrap();
        assert_eq!(m.check("x"), Ok(()));
        assert_eq!(m.service_for(Some(&airplay)), Some(&airplay));
        assert_eq!(m.service_for(None), None, "not approved");
        assert_eq!(m.service_for(Some(&radio)), None, "approved for another");
        let m = Manifest::parse("wasm=x.wasm\n").unwrap();
        assert_eq!(m.service_for(Some(&airplay)), None, "not a frontend");
        // Named and approved, but it came from the catalog.
        let m = Manifest::parse("wasm=x.wasm\nfrontend=airplay\nsource=catalog\ncrate=neochumby-x@1.0.0\n").unwrap();
        assert_eq!(m.service_for(Some(&airplay)), None);
        assert!(m.check("x").unwrap_err().contains("catalog"));
    }

    #[test]
    fn taps_round_trip() {
        let every: Vec<u8> = (0..=255).collect();
        assert_eq!(unescape(&escape(&every)).unwrap(), every);
        assert_eq!(unescape(r"\e[A\x03\\\t\r").unwrap(), b"\x1b[A\x03\\\t\r");
    }

    #[test]
    fn access_is_a_set_of_words() {
        let a: Access = "root,fb".parse().unwrap();
        assert!(a.has(Word::Root) && a.has(Word::Fb) && !a.has(Word::Touch));
        assert_eq!(a.to_string(), "fb,root");
        assert_eq!(a.for_catalog(), Access::NONE.with(Word::Fb));
        for w in Word::ALL {
            assert_eq!(w.as_str().parse(), Ok(w));
            assert_eq!(Access::from_iter([w]).words().collect::<Vec<_>>(), [w]);
        }
        let never: Vec<&str> = Word::ALL.iter().filter(|w| w.never_for_catalog()).map(|w| w.as_str()).collect();
        assert_eq!(never, ["system", "network", "terminal", "logs", "storage", "root"]);
        let both: Access = "fb,touch".parse().unwrap();
        assert_eq!(both.without(Access::NONE.with(Word::Fb)), Access::NONE.with(Word::Touch));
        // serde's way: a list of words, each known and once.
        use crate::channel::{decode, encode};
        assert_eq!(decode::<Access>(&encode(&both).unwrap()).unwrap(), both);
        assert!(decode::<Access>(&encode(&vec![Word::Fb, Word::Fb]).unwrap()).is_err());
        assert!(decode::<Access>(&[1, Word::ALL.len() as u8]).is_err());
    }

    #[test]
    fn read_tells_no_manifest_from_a_bad_one() {
        let dir = std::env::temp_dir().join(format!("neochumby-proto-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(Manifest::read(&dir).unwrap_err().kind(), io::ErrorKind::NotFound);
        std::fs::write(dir.join(FILE), "exec=x\n").unwrap();
        assert_eq!(Manifest::read(&dir).unwrap().exec.unwrap().as_str(), "x");
        for bad in [&b"exec=\n"[..], b"title=\xff\n", &[b'\n'; MAX_LEN + 9]] {
            std::fs::write(dir.join(FILE), bad).unwrap();
            assert_eq!(Manifest::read(&dir).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
