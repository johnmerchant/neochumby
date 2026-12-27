//! The messages, after the handshake. Each is a tag byte and its fields:
//! strings as a u16 length and UTF-8, numbers big-endian, hashes as their
//! 32 bytes, a yes or no as 0 or 1.
//!
//! What a field may hold is its type's to say ([`Name`], [`Sha256`],
//! [`Settings`]...), checked as the message is decoded, so a message in
//! hand is a valid one. One too long to encode is an error, never cut.
//!
//! Tags taken: 1-18 the core and sync, with 19 [`Msg::SyncRefused`];
//! 32-39 the developer link (crate::dev); 41 [`Msg::SyncNow`]; 42
//! [`Msg::Hello`]; 43 [`Msg::Config`]. Tags 0, 3, 4, 5, 9 and 40 were
//! older versions', and are never to be used again.
//!
//! # Versions
//!
//! Version 3 is the oldest this build speaks ([`crate::OLDEST`]): each
//! message has the version that brought it in ([`Msg::since`]), and a
//! [`Session`](crate::Session) sends only messages of its negotiated
//! version or older (crate::version has how the two ends agree on it), so
//! a peer is never sent a message it cannot decode. An encoding, once it
//! has shipped, never changes: a new field is a new message. (Until there
//! are Chumbys to keep working, a break moves [`crate::OLDEST`] instead.)
//!
//! # Unknown messages
//!
//! A tag this build doesn't know decodes as [`Msg::Unknown`], not as an
//! error; a malformed body of a known tag is still an error. Receivers go
//! by one rule:
//!
//! - Where a receiver takes whatever comes next (a companion's frames, the
//!   developer link's log and requests, the first message after `Config`),
//!   it skips an `Unknown` and carries on.
//! - Where it waits for one particular answer (the handshake, a sync
//!   round, a screenshot's pixels), an `Unknown` is unexpected, and an
//!   error like any other unexpected message.
//!
//! So a later version may add a message of either kind. One that a peer
//! may ignore (a hint, a notice) needs nothing more; one that must be
//! understood is sent only once the version that has it is agreed.

use std::io;
use std::num::NonZeroU16;

use crate::dev::Input;
use crate::{MAX_MSG, Name, Settings, Sha256, invalid};

/// One file of a synced set: its path in the tree, its
/// size, and its SHA-256. The path is as it came: neochumby-sync checks a
/// whole manifest at once (its `manifest::validate`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SyncEntry {
    pub path: String,
    pub size: u64,
    pub sha256: Sha256,
}

/// What neochumbyd says after `Welcome`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The newest protocol version it speaks.
    pub version: u16,
    /// Its clock as it sent this, in seconds since the epoch, UTC, if it
    /// knows: for a Chumby that has no clock of its own to go by.
    pub clock: Option<u64>,
    /// This Chumby's settings as its owner chose them on the server.
    pub settings: Settings,
}

/// How a sync round ended, in the Chumby's words for neochumbyd's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncDone {
    /// The tree is the live set.
    Live(String),
    /// None can start until the Chumby restarts: the set it would write is
    /// the one running.
    NeedsRestart(String),
    /// It failed, or can't start.
    Failed(String),
}

/// A screen's size, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenSize {
    pub width: NonZeroU16,
    pub height: NonZeroU16,
}

impl ScreenSize {
    /// None if either is 0.
    pub fn new(width: u16, height: u16) -> Option<ScreenSize> {
        Some(ScreenSize { width: NonZeroU16::new(width)?, height: NonZeroU16::new(height)? })
    }

    pub fn pixels(self) -> usize {
        usize::from(self.width.get()) * usize::from(self.height.get())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// Chumby, first: who it is, and the newest protocol version it speaks.
    Hello { version: u16, name: Name },
    /// neochumbyd: paired; carry on.
    Welcome,
    /// neochumbyd: this key is not one it has; the connection ends.
    Unpaired,
    /// Chumby: connect me to this app's companion (apps/<app> in the tree).
    Open { app: Name },
    /// Either way, once open: one frame for, or from, the companion. What
    /// it holds is the app's business.
    Data(Vec<u8>),
    /// neochumbyd: the companion has gone (or the app has none).
    Closed,
    /// neochumbyd, right after `Welcome`; and again on the developer link,
    /// before each `Input`.
    Config(Config),
    /// Chumby, after `Config`: starts a round. `live` is the digest of its
    /// live set's manifest, if it has one.
    SyncHave { live: Option<Sha256> },
    /// neochumbyd: the live set is the tree already; the round is over.
    SyncUpToDate,
    /// neochumbyd: the tree differs; send the standby set's manifest.
    SyncWant,
    /// neochumbyd, in place of `SyncUpToDate` or `SyncWant`: a tree it
    /// will not send, and why. The round is over.
    SyncRefused(String),
    /// Either way, part of a manifest, in path order: the Chumby's standby
    /// set after `SyncWant`, then the tree's from neochumbyd. `last` ends it.
    SyncManifest { entries: Vec<SyncEntry>, last: bool },
    /// neochumbyd: one of the files the standby set lacks. Its `size` bytes
    /// follow as `SyncData`.
    SyncFile(SyncEntry),
    /// neochumbyd: the next bytes of the file being sent.
    SyncData(Vec<u8>),
    /// neochumbyd: every file the standby set lacked has been sent.
    SyncEnd,
    /// Chumby: how a round ended; or, in place of `SyncHave`, why none can
    /// start (never [`SyncDone::Live`]).
    SyncDone(SyncDone),
    /// Chumby, between `SyncEnd` and its `SyncDone`: still working (hashing
    /// files kept from a round cut short), `done` of `total` bytes. Each
    /// one restarts neochumbyd's wait.
    SyncProgress { done: u64, total: u64 },
    /// Chumby, after `Config`, in place of `Open`: this connection is the
    /// developer link ([`crate::dev`]). The Chumby streams its log on it,
    /// and neochumbyd may ask for a restart or a screenshot.
    Dev,
    /// Chumby, on the developer link: lines of its log, oldest first, each
    /// without its newline. neochumbyd keeps the last few thousand.
    Log(Vec<String>),
    /// neochumbyd, on the developer link: end the apps and services and
    /// start the session again from the tree (`neochumbyd restart NAME`).
    Restart,
    /// neochumbyd, on the developer link: send the screen
    /// (`neochumbyd shot NAME OUT.png`).
    Shot,
    /// Chumby, answering `Shot`: the screen is this size, and follows as
    /// `Data`, width x height RGB565 pixels, little-endian, row by row, in
    /// as many messages as it takes. None: no screen, and nothing follows.
    Screen(Option<ScreenSize>),
    /// neochumbyd, on the developer link of a Chumby set `dev=on`: a touch,
    /// or the top button (`neochumbyd tap`, `neochumbyd button`).
    Input(Input),
    /// Chumby, answering each `Input` (a tap once it has let go): done, or
    /// why not.
    Done(Result<(), String>),
    /// neochumbyd, on the developer link: start a sync round now, not at
    /// the next minute (`neochumbyd sync NAME`).
    SyncNow,
    /// A tag this build doesn't know, from a newer peer (or one older than
    /// [`crate::OLDEST`]), and its body as it came. See the module's
    /// documentation for when it is skipped. Never sent:
    /// [`Session::send`](crate::Session::send) refuses it.
    Unknown { tag: u8, body: Vec<u8> },
}

/// A message being encoded.
struct Out(Vec<u8>);

impl Out {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }

    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }

    fn flag(&mut self, v: bool) {
        self.u8(v.into());
    }

    fn bytes(&mut self, b: &[u8]) {
        self.0.extend_from_slice(b);
    }

    /// How many of something follow.
    fn count(&mut self, n: usize) -> io::Result<()> {
        self.u16(n.try_into().map_err(|_| too_long())?);
        Ok(())
    }

    fn string(&mut self, s: &str) -> io::Result<()> {
        self.count(s.len())?;
        self.bytes(s.as_bytes());
        Ok(())
    }

    fn entry(&mut self, e: &SyncEntry) -> io::Result<()> {
        self.string(&e.path)?;
        self.u64(e.size);
        self.bytes(e.sha256.as_bytes());
        Ok(())
    }
}

fn too_long() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "message too long")
}

/// What is left of a message being decoded.
struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let (h, t) = self.0.split_first_chunk::<N>().ok_or_else(|| invalid("short message"))?;
        self.0 = t;
        Ok(*h)
    }

    fn u8(&mut self) -> io::Result<u8> {
        self.take::<1>().map(|[b]| b)
    }

    fn u16(&mut self) -> io::Result<u16> {
        self.take().map(u16::from_be_bytes)
    }

    fn u64(&mut self) -> io::Result<u64> {
        self.take().map(u64::from_be_bytes)
    }

    fn flag(&mut self) -> io::Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid("not a flag")),
        }
    }

    fn string(&mut self) -> io::Result<String> {
        let n = usize::from(self.u16()?);
        let (h, t) = self.0.split_at_checked(n).ok_or_else(|| invalid("short message"))?;
        self.0 = t;
        String::from_utf8(h.to_vec()).map_err(|_| invalid("not UTF-8"))
    }

    fn name(&mut self) -> io::Result<Name> {
        self.string()?.try_into().map_err(invalid)
    }

    fn sha256(&mut self) -> io::Result<Sha256> {
        self.take().map(Sha256::new)
    }

    fn entry(&mut self) -> io::Result<SyncEntry> {
        Ok(SyncEntry { path: self.string()?, size: self.u64()?, sha256: self.sha256()? })
    }

    /// As many as the count that comes first says. Nothing is set aside on
    /// the count's word alone.
    fn list<T>(&mut self, mut one: impl FnMut(&mut Self) -> io::Result<T>) -> io::Result<Vec<T>> {
        let n = self.u16()?;
        let mut out = Vec::new();
        for _ in 0..n {
            out.push(one(self)?);
        }
        Ok(out)
    }

    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }
}

impl Msg {
    /// The protocol version that brought this message in; None for
    /// [`Msg::Unknown`], which is never sent.
    pub fn since(&self) -> Option<u16> {
        match self {
            Msg::Unknown { .. } => None,
            _ => Some(crate::OLDEST),
        }
    }

    /// Its bytes; [`io::ErrorKind::InvalidInput`] if it is longer than
    /// [`MAX_MSG`], or a string or list in it than a u16 counts.
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        let mut o = Out(Vec::new());
        match self {
            Msg::Hello { version, name } => {
                o.u8(42);
                o.u16(*version);
                o.string(name)?;
            }
            Msg::Welcome => o.u8(1),
            Msg::Unpaired => o.u8(2),
            Msg::Open { app } => {
                o.u8(6);
                o.string(app)?;
            }
            Msg::Data(d) => {
                o.u8(7);
                o.bytes(d);
            }
            Msg::Closed => o.u8(8),
            Msg::Config(Config { version, clock, settings }) => {
                o.u8(43);
                o.u16(*version);
                o.flag(clock.is_some());
                if let Some(t) = clock {
                    o.u64(*t);
                }
                let pairs = settings.to_pairs();
                o.count(pairs.len())?;
                for (k, v) in &pairs {
                    o.string(k)?;
                    o.string(v)?;
                }
            }
            Msg::SyncHave { live } => {
                o.u8(10);
                o.flag(live.is_some());
                if let Some(h) = live {
                    o.bytes(h.as_bytes());
                }
            }
            Msg::SyncUpToDate => o.u8(11),
            Msg::SyncWant => o.u8(12),
            Msg::SyncRefused(why) => {
                o.u8(19);
                o.string(why)?;
            }
            Msg::SyncManifest { entries, last } => {
                o.u8(13);
                o.flag(*last);
                o.count(entries.len())?;
                for e in entries {
                    o.entry(e)?;
                }
            }
            Msg::SyncFile(e) => {
                o.u8(14);
                o.entry(e)?;
            }
            Msg::SyncData(d) => {
                o.u8(15);
                o.bytes(d);
            }
            Msg::SyncEnd => o.u8(16),
            Msg::SyncDone(how) => {
                o.u8(17);
                let (how, detail) = match how {
                    SyncDone::Failed(d) => (0, d),
                    SyncDone::Live(d) => (1, d),
                    SyncDone::NeedsRestart(d) => (2, d),
                };
                o.u8(how);
                o.string(detail)?;
            }
            Msg::SyncProgress { done, total } => {
                o.u8(18);
                o.u64(*done);
                o.u64(*total);
            }
            Msg::Dev => o.u8(32),
            Msg::Log(lines) => {
                o.u8(33);
                o.count(lines.len())?;
                for l in lines {
                    o.string(l)?;
                }
            }
            Msg::Restart => o.u8(34),
            Msg::Shot => o.u8(35),
            Msg::Screen(size) => {
                o.u8(36);
                o.u16(size.map_or(0, |s| s.width.get()));
                o.u16(size.map_or(0, |s| s.height.get()));
            }
            Msg::Input(Input::Tap { x, y, hold }) => {
                o.u8(37);
                o.u16(*x);
                o.u16(*y);
                o.u16(hold.ms());
            }
            Msg::Input(Input::Button { down }) => {
                o.u8(38);
                o.flag(*down);
            }
            Msg::Done(r) => {
                o.u8(39);
                o.flag(r.is_ok());
                o.string(r.as_ref().err().map_or("", String::as_str))?;
            }
            Msg::SyncNow => o.u8(41),
            Msg::Unknown { tag, body } => {
                o.u8(*tag);
                o.bytes(body);
            }
        }
        if o.0.len() > MAX_MSG { Err(too_long()) } else { Ok(o.0) }
    }

    pub fn decode(b: &[u8]) -> io::Result<Msg> {
        if b.len() > MAX_MSG {
            return Err(invalid("message too long"));
        }
        let mut r = In(b);
        let m = match r.u8().map_err(|_| invalid("empty message"))? {
            1 => Msg::Welcome,
            2 => Msg::Unpaired,
            6 => Msg::Open { app: r.name()? },
            7 => Msg::Data(r.rest().to_vec()),
            8 => Msg::Closed,
            10 => Msg::SyncHave { live: if r.flag()? { Some(r.sha256()?) } else { None } },
            11 => Msg::SyncUpToDate,
            12 => Msg::SyncWant,
            13 => {
                let last = r.flag()?;
                Msg::SyncManifest { entries: r.list(In::entry)?, last }
            }
            14 => Msg::SyncFile(r.entry()?),
            15 => Msg::SyncData(r.rest().to_vec()),
            16 => Msg::SyncEnd,
            17 => {
                let how = match r.u8()? {
                    0 => SyncDone::Failed,
                    1 => SyncDone::Live,
                    2 => SyncDone::NeedsRestart,
                    _ => return Err(invalid("not how a round ends")),
                };
                Msg::SyncDone(how(r.string()?))
            }
            18 => Msg::SyncProgress { done: r.u64()?, total: r.u64()? },
            19 => Msg::SyncRefused(r.string()?),
            32 => Msg::Dev,
            33 => Msg::Log(r.list(In::string)?),
            34 => Msg::Restart,
            35 => Msg::Shot,
            36 => match (r.u16()?, r.u16()?) {
                (0, 0) => Msg::Screen(None),
                (w, h) => Msg::Screen(Some(ScreenSize::new(w, h).ok_or_else(|| invalid("a screen of no pixels"))?)),
            },
            37 => Msg::Input(Input::Tap { x: r.u16()?, y: r.u16()?, hold: r.u16()?.try_into().map_err(invalid)? }),
            38 => Msg::Input(Input::Button { down: r.flag()? }),
            39 => match (r.flag()?, r.string()?) {
                (true, why) if !why.is_empty() => return Err(invalid("done, and why not")),
                (true, _) => Msg::Done(Ok(())),
                (false, why) => Msg::Done(Err(why)),
            },
            41 => Msg::SyncNow,
            42 => Msg::Hello { version: r.u16()?, name: r.name()? },
            43 => {
                let version = r.u16()?;
                let clock = if r.flag()? { Some(r.u64()?) } else { None };
                let pairs = r.list(|r| Ok((r.string()?, r.string()?)))?;
                Msg::Config(Config { version, clock, settings: Settings::from_pairs(pairs).map_err(invalid)? })
            }
            tag => Msg::Unknown { tag, body: r.rest().to_vec() },
        };
        if !r.0.is_empty() {
            return Err(invalid("trailing bytes"));
        }
        Ok(m)
    }
}
