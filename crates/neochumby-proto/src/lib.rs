//! How a Chumby and its neochumbyd talk: TLS 1.3, over TCP or, on an
//! emulated Chumby, over a serial line shared by several connections
//! ([`mux`]); the session is the same either way ([`Stream`]). Its
//! key exchange is post-quantum ([`pq`]).
//!
//! **Experimental and unstable**: any release may break anything. Built
//! for [neochumby](https://github.com/johnmerchant/neochumby), and
//! published to start an SDK for it.
//!
//! Each side has a static key, its [`Identity`], and presents its public
//! half in the handshake: TLS with raw public keys (RFC 7250; Ed25519 and ML-DSA-65 together), no
//! certificates. Each side checks the other's key before the connection
//! carries anything: the Chumby against the server key on its stick
//! ([`Session::connect`]), neochumbyd against the keys registered with it
//! ([`Session::accept`]), which turns any other away. Keys are learnt when a
//! stick is made (tools/stick), never over this protocol.
//!
//! ChaCha20-Poly1305 either way: the Chumby's ARM926 has no AES
//! instructions. Blocking std I/O: the Chumby has one connection, and
//! neochumbyd gives each a thread.
//!
//! An app with a server half (its companion, run by neochumbyd) talks to it
//! through the session: the Chumby's half sends [`Msg::Open`], and frames
//! then go both ways as [`Msg::Data`], each one a [`frame`] on the
//! companion's stdin or stdout.
//!
//! A Chumby keeps a copy of its tree on its stick, in step with neochumbyd, through the `Sync*` messages (neochumby-sync has
//! the rounds they make up).
//!
//! A paired Chumby's session also keeps a connection of its own, the
//! developer link ([`dev`]): it sends [`Msg::Dev`], streams its log as
//! [`Msg::Log`], and answers [`Msg::Restart`] and [`Msg::Shot`], so that
//! working on a Chumby needs no shell on it; and, only on a Chumby its
//! owner set `dev=on`, [`Msg::Input`].
//!
//! The protocol has a [`VERSION`], agreed on as each connection starts
//! ([`version`]). What a message holds is checked as it is decoded: a
//! [`Name`], a key, the [`Settings`] a [`Msg::Config`] brings. An app's
//! `manifest` in the tree is a [`Manifest`], to all that read one. What an app and its companion say to each other
//! is the app's own business; [`channel`] carries it as typed messages.
//!
//! Built for WebAssembly, for an app the wasm runner runs, it has the
//! messages, frames, channels and settings, and nothing that makes a
//! connection: no TLS, no keys and no [`Stream`].

use std::fmt::Write as _;
use std::io;
#[cfg(not(target_family = "wasm"))]
use std::io::{Read, Write};
#[cfg(not(target_family = "wasm"))]
use std::net::TcpStream;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(not(target_family = "wasm"))]
use std::time::{Duration, Instant};

pub mod catalog;
pub mod channel;
pub mod dev;
#[cfg(not(target_family = "wasm"))]
mod identity;
pub mod manifest;
mod msg;
#[cfg(not(target_family = "wasm"))]
pub mod mux;
mod name;
#[cfg(not(target_family = "wasm"))]
pub mod pq;
pub mod server;
pub mod settings;
#[cfg(not(target_family = "wasm"))]
pub mod version;
pub use manifest::Manifest;
pub use msg::{Config, Msg, ScreenSize, SyncDone, SyncEntry};
pub use name::{BadHash, BadName, MAX_NAME, Name, PublicKey, Sha256, valid_name};
pub use server::Server;
pub use settings::Settings;

/// The newest protocol version this build speaks. [`version`] has how two
/// ends agree on one, and [`Msg`] what each version added.
///
/// - 3: the version in `Hello` and `Config`, and messages whose fields are
///   checked as they come. Nothing older is spoken.
pub const VERSION: u16 = 3;

/// The oldest protocol version this build speaks: a peer that speaks none
/// as new is refused.
pub const OLDEST: u16 = 3;

/// A companion's frames, on its stdin and stdout: a u32 big-endian length,
/// then that many bytes, at most [`MAX_FRAME`].
pub mod frame {
    use std::io::{self, Read, Write};

    /// What one [`crate::Msg::Data`] carries.
    pub const MAX_FRAME: usize = crate::MAX_MSG - 1;

    pub fn write(w: &mut impl Write, b: &[u8]) -> io::Result<()> {
        if b.len() > MAX_FRAME {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "frame too long"));
        }
        let mut f = Vec::with_capacity(4 + b.len());
        f.extend_from_slice(&(b.len() as u32).to_be_bytes());
        f.extend_from_slice(b);
        w.write_all(&f)?;
        w.flush()
    }

    /// The next frame, or None at the end of the stream.
    pub fn read(r: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
        let mut len = [0u8; 4];
        match r.read_exact(&mut len) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            r => r?,
        }
        let n = u32::from_be_bytes(len) as usize;
        if n > MAX_FRAME {
            return Err(crate::invalid("frame too long"));
        }
        let mut b = vec![0u8; n];
        r.read_exact(&mut b)?;
        Ok(Some(b))
    }
}

#[cfg(not(target_family = "wasm"))]
mod tls;

#[cfg(not(target_family = "wasm"))]
pub use identity::Identity;
#[cfg(not(target_family = "wasm"))]
pub use tls::Session;

/// What a session runs over: a byte stream both ways, whose reads and
/// writes can each be given a deadline. A TCP connection, a Unix socket,
/// or one connection on a serial line ([`mux::Channel`]).
#[cfg(not(target_family = "wasm"))]
pub trait Stream: io::Read + io::Write + Send {
    /// As [`TcpStream::set_read_timeout`]: a read that waits this long
    /// fails with [`io::ErrorKind::WouldBlock`] or
    /// [`io::ErrorKind::TimedOut`]; None waits for ever.
    fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()>;
    /// As [`TcpStream::read_timeout`].
    fn read_timeout(&self) -> io::Result<Option<Duration>>;
    /// As [`TcpStream::set_write_timeout`].
    fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()>;
}

#[cfg(not(target_family = "wasm"))]
impl Stream for TcpStream {
    fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        TcpStream::set_read_timeout(self, t)
    }

    fn read_timeout(&self) -> io::Result<Option<Duration>> {
        TcpStream::read_timeout(self)
    }

    fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        TcpStream::set_write_timeout(self, t)
    }
}

/// A stream chosen at run time (TCP or a Unix socket, say).
#[cfg(not(target_family = "wasm"))]
impl<S: Stream + ?Sized> Stream for Box<S> {
    fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        (**self).set_read_timeout(t)
    }

    fn read_timeout(&self) -> io::Result<Option<Duration>> {
        (**self).read_timeout()
    }

    fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        (**self).set_write_timeout(t)
    }
}

#[cfg(unix)]
impl Stream for UnixStream {
    fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        UnixStream::set_read_timeout(self, t)
    }

    fn read_timeout(&self) -> io::Result<Option<Duration>> {
        UnixStream::read_timeout(self)
    }

    fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        UnixStream::set_write_timeout(self, t)
    }
}

/// A handshake's socket: each read waits only for what is left until the
/// deadline, if there is one, and fails at it.
#[cfg(not(target_family = "wasm"))]
pub(crate) struct ByDeadline<'a> {
    pub tcp: &'a mut dyn Stream,
    pub deadline: Option<Instant>,
}

#[cfg(not(target_family = "wasm"))]
impl Read for ByDeadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(d) = self.deadline {
            let left = d.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "the handshake took too long"));
            }
            self.tcp.set_read_timeout(Some(left))?;
        }
        self.tcp.read(buf)
    }
}

#[cfg(not(target_family = "wasm"))]
impl Write for ByDeadline<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tcp.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

#[cfg(not(target_family = "wasm"))]
impl Session {
    /// A Chumby's side: a session with the neochumbyd holding
    /// `server_key`, or [`io::ErrorKind::PermissionDenied`] if the one
    /// answering holds another.
    pub fn connect(stream: impl Stream + 'static, me: &Identity, server_key: &PublicKey) -> io::Result<Session> {
        let s = Session::client(Box::new(stream), me)?;
        if s.peer() != server_key {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "not the paired neochumbyd's key"));
        }
        Ok(s)
    }

    /// neochumbyd's side, the whole handshake and refusal by `deadline`
    /// ([`io::ErrorKind::TimedOut`] if not), however the peer spaces out what
    /// it sends. A key `known` doesn't take gets [`Msg::Unpaired`], and
    /// nothing else, and this fails with [`io::ErrorKind::PermissionDenied`].
    pub fn accept(
        stream: impl Stream + 'static,
        me: &Identity,
        deadline: Instant,
        known: impl FnOnce(&PublicKey) -> bool,
    ) -> io::Result<Session> {
        let mut s = Session::server(Box::new(stream), me, Some(deadline))?;
        if known(s.peer()) {
            return Ok(s);
        }
        let key = *s.peer();
        // Its Hello, which it sends before it can hear anything, is read so
        // that closing doesn't reset the connection over the answer.
        let _ = s.recv_by(deadline.min(Instant::now() + Duration::from_secs(2)));
        let _ = s.send(&Msg::Unpaired);
        Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("key {key} is not registered: refused")))
    }

    /// The next message, if it comes by `deadline`;
    /// [`io::ErrorKind::TimedOut`] if not. As with
    /// [`Session::recv_timeout`], nothing is lost by the wait.
    pub fn recv_by(&mut self, deadline: Instant) -> io::Result<Msg> {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "no message in time"));
            }
            if let Some(m) = self.recv_timeout(left)? {
                return Ok(m);
            }
        }
    }
}

/// neochumbyd's port for this protocol.
pub const API_PORT: u16 = 7340;

/// The most a [`Msg`] may take, encoded: what one Noise message carries.
pub const MAX_MSG: usize = 65535 - 16;

fn invalid(what: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// Bytes as lower-case hex.
pub fn hex(b: &[u8]) -> String {
    b.iter().fold(String::with_capacity(2 * b.len()), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// The inverse of [`hex`], in either case; space around it is dropped.
pub fn unhex(s: &str) -> io::Result<Vec<u8>> {
    let digit = |b: u8| char::from(b).to_digit(16).and_then(|d| u8::try_from(d).ok());
    let (pairs, []) = s.trim().as_bytes().as_chunks::<2>() else { return Err(invalid("odd-length hex")) };
    pairs
        .iter()
        .map(|&[h, l]| Some(digit(h)? << 4 | digit(l)?))
        .collect::<Option<_>>()
        .ok_or_else(|| invalid("not hex"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    fn name(s: &str) -> Name {
        s.parse().unwrap()
    }

    fn hello(who: &str) -> Msg {
        Msg::Hello { version: 3, name: name(who) }
    }

    /// A connected pair, each side's key checked.
    fn connected() -> (Session, Session, PublicKey, PublicKey) {
        let (server, chumby) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let (sp, cp) = (server.public(), chumby.public());
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let by = Instant::now() + Duration::from_secs(20);
        let t = std::thread::spawn(move || Session::accept(l.accept().unwrap().0, &server, by, |k| k == &cp).unwrap());
        let c = Session::connect(TcpStream::connect(addr).unwrap(), &chumby, &sp).unwrap();
        (t.join().unwrap(), c, sp, cp)
    }

    #[test]
    fn handshake_and_messages() {
        let (mut s, mut c, sp, cp) = connected();
        assert_eq!((s.peer(), c.peer()), (&cp, &sp));
        c.send(&hello("kitchen_chumby")).unwrap();
        assert_eq!(s.recv().unwrap(), hello("kitchen_chumby"));
        // Nothing for a while: a timeout, and nothing lost by it.
        assert_eq!(s.recv_timeout(Duration::from_millis(50)).unwrap(), None);
        s.send(&Msg::Data(vec![7; 40000])).unwrap();
        s.send(&Msg::Closed).unwrap();
        // Waits that end mid-message keep what came.
        let mut got = Vec::new();
        while got.len() < 2 {
            if let Some(m) = c.recv_timeout(Duration::from_millis(1)).unwrap() {
                got.push(m);
            }
        }
        assert_eq!(got, [Msg::Data(vec![7; 40000]), Msg::Closed]);
    }

    /// A key neochumbyd doesn't have hears `Unpaired` and nothing else; a
    /// server key the Chumby doesn't expect is refused on its side.
    #[test]
    fn unexpected_keys() {
        let (server, chumby) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let sp = server.public();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let by = Instant::now() + Duration::from_secs(20);
        let t = std::thread::spawn(move || {
            Session::accept(l.accept().unwrap().0, &server, by, |_| false).err().unwrap().kind()
        });
        let mut c = Session::connect(TcpStream::connect(addr).unwrap(), &chumby, &sp).unwrap();
        c.send(&hello("den")).unwrap();
        assert_eq!(c.recv().unwrap(), Msg::Unpaired);
        assert_eq!(t.join().unwrap(), io::ErrorKind::PermissionDenied);

        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            let by = Instant::now() + Duration::from_secs(20);
            Session::accept(l.accept().unwrap().0, &Identity::generate().unwrap(), by, |_| true)
        });
        let r = Session::connect(TcpStream::connect(addr).unwrap(), &Identity::generate().unwrap(), &sp);
        assert_eq!(r.err().unwrap().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn deadlines() {
        let (mut s, mut c, _, _) = connected();
        let t = Instant::now();
        let e = s.recv_by(t + Duration::from_millis(100)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert!(t.elapsed() >= Duration::from_millis(100));
        c.send(&Msg::Closed).unwrap();
        assert_eq!(s.recv_by(Instant::now() + Duration::from_secs(5)).unwrap(), Msg::Closed);
        assert_eq!(s.recv_by(Instant::now()).unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn identities_round_trip() {
        let id = Identity::generate().unwrap();
        let again = Identity::from_secret(&id.secret()).unwrap();
        assert_eq!(again.public(), id.public());
        assert_eq!(id.public().to_string().parse::<PublicKey>().unwrap(), id.public());
        assert_eq!(unhex(" 00Ff\n").unwrap(), [0, 255]);
        assert!(unhex("+f").is_err() && unhex("0").is_err() && unhex("é").is_err());
    }

    /// Every message as version 3 encodes it, byte for byte. Once Chumbys
    /// are out there that decode these, they never change.
    fn version_3() -> Vec<(Msg, Vec<u8>)> {
        let e = |p: &str, size: u64, h: u8| SyncEntry { path: p.into(), size, sha256: Sha256::new([h; 32]) };
        let entry = |p: &[u8], size: u64, h: u8| [&[0, p.len() as u8][..], p, &size.to_be_bytes(), &[h; 32]].concat();
        let mut settings = Settings::default();
        (settings.start, settings.dev) = (Some(name("wx")), true);
        let hold = |ms: u16| dev::Hold::try_from(ms).unwrap();
        vec![
            (hello("den"), b"\x2a\x00\x03\x00\x03den".to_vec()),
            (Msg::Welcome, vec![1]),
            (Msg::Unpaired, vec![2]),
            (Msg::Open { app: name("logs") }, b"\x06\x00\x04logs".to_vec()),
            (Msg::Data(vec![9, 8]), vec![7, 9, 8]),
            (Msg::Closed, vec![8]),
            (Msg::Config(Config { version: 3, clock: None, settings: Settings::default() }), vec![43, 0, 3, 0, 0, 0]),
            (
                Msg::Config(Config { version: 3, clock: Some(258), settings }),
                b"\x2b\x00\x03\x01\0\0\0\0\0\0\x01\x02\x00\x02\x00\x05start\x00\x02wx\x00\x03dev\x00\x02on".to_vec(),
            ),
            (Msg::SyncHave { live: None }, vec![10, 0]),
            (Msg::SyncHave { live: Some(Sha256::new([3; 32])) }, [&[10, 1][..], &[3; 32]].concat()),
            (Msg::SyncUpToDate, vec![11]),
            (Msg::SyncWant, vec![12]),
            (Msg::SyncRefused("no".into()), b"\x13\x00\x02no".to_vec()),
            (Msg::SyncManifest { entries: vec![], last: false }, vec![13, 0, 0, 0]),
            (
                Msg::SyncManifest { entries: vec![e("a", 1, 2), e("b/c", 1 << 33, 255)], last: true },
                [&[13, 1, 0, 2][..], &entry(b"a", 1, 2), &entry(b"b/c", 1 << 33, 255)].concat(),
            ),
            (Msg::SyncFile(e("b", 5, 6)), [&[14][..], &entry(b"b", 5, 6)].concat()),
            (Msg::SyncData(vec![1]), vec![15, 1]),
            (Msg::SyncEnd, vec![16]),
            (Msg::SyncDone(SyncDone::Failed("no".into())), b"\x11\x00\x00\x02no".to_vec()),
            (Msg::SyncDone(SyncDone::Live("ok".into())), b"\x11\x01\x00\x02ok".to_vec()),
            (Msg::SyncDone(SyncDone::NeedsRestart("b".into())), b"\x11\x02\x00\x01b".to_vec()),
            (Msg::SyncProgress { done: 1, total: 2 }, [&[18][..], &1u64.to_be_bytes(), &2u64.to_be_bytes()].concat()),
            (Msg::Dev, vec![32]),
            (Msg::Log(vec![]), vec![33, 0, 0]),
            (
                Msg::Log(vec!["a".into(), String::new(), "é".into()]),
                b"\x21\x00\x03\x00\x01a\x00\x00\x00\x02\xc3\xa9".to_vec(),
            ),
            (Msg::Restart, vec![34]),
            (Msg::Shot, vec![35]),
            (Msg::Screen(ScreenSize::new(320, 240)), vec![36, 1, 64, 0, 240]),
            (Msg::Screen(None), vec![36, 0, 0, 0, 0]),
            (Msg::Input(dev::Input::Tap { x: 1, y: 2, hold: hold(3) }), vec![37, 0, 1, 0, 2, 0, 3]),
            (Msg::Input(dev::Input::Tap { x: 319, y: 239, hold: hold(10_000) }), vec![37, 1, 63, 0, 239, 39, 16]),
            (Msg::Input(dev::Input::Button { down: true }), vec![38, 1]),
            (Msg::Input(dev::Input::Button { down: false }), vec![38, 0]),
            (Msg::Done(Ok(())), vec![39, 1, 0, 0]),
            (Msg::Done(Err("no".into())), b"\x27\x00\x00\x02no".to_vec()),
            (Msg::SyncNow, vec![41]),
        ]
    }

    #[test]
    fn version_3_encodings_are_pinned() {
        for (m, bytes) in version_3() {
            assert_eq!(m.since(), Some(3), "{m:?}");
            assert_eq!(m.encode().unwrap(), bytes, "{m:?}");
            assert_eq!(Msg::decode(&bytes).unwrap(), m);
        }
    }

    /// Cut short anywhere, or with a byte more, a message is refused; but
    /// for the three whose body is whatever is there.
    #[test]
    fn a_message_is_its_whole_length_and_no_more() {
        for (m, bytes) in version_3() {
            if matches!(m, Msg::Data(_) | Msg::SyncData(_)) {
                continue;
            }
            for n in 0..bytes.len() {
                assert!(Msg::decode(&bytes[..n]).is_err(), "{m:?} cut to {n}");
            }
            assert!(Msg::decode(&[&bytes[..], &[0]].concat()).is_err(), "{m:?} and a byte");
        }
    }

    #[test]
    fn what_a_field_cant_hold_is_refused() {
        let over = (dev::MAX_HOLD_MS + 1).to_be_bytes();
        for (what, b) in [
            ("a name with a capital", &b"\x2a\x00\x03\x00\x03Den"[..]),
            ("no name", &b"\x2a\x00\x03\x00\x00"[..]),
            ("an app that is a path", &b"\x06\x00\x02.."[..]),
            ("a flag of 2", &[13, 2, 0, 0]),
            ("a flag of 2", &[38, 2]),
            ("an ending of 3", &[17, 3, 0, 0]),
            ("a string not UTF-8", &[19, 0, 1, 0xff]),
            ("a count past the end", &[33, 0xff, 0xff]),
            ("a screen of one side", &[36, 1, 64, 0, 0]),
            ("a hold past the limit", &[37, 0, 1, 0, 2, over[0], over[1]]),
            ("done, and why not", &[39, 1, 0, 1, b'x']),
            ("a setting not its key's", &b"\x2b\x00\x03\x00\x00\x01\x00\x03dev\x00\x03yes"[..]),
            ("a setting twice", &b"\x2b\x00\x03\x00\x00\x02\x00\x01a\x00\x01b\x00\x01a\x00\x01b"[..]),
        ] {
            assert_eq!(Msg::decode(b).unwrap_err().kind(), io::ErrorKind::InvalidData, "{what}");
        }
        assert!(Msg::decode(&vec![7; MAX_MSG + 1]).is_err());
    }

    /// What doesn't fit is an error, not a message cut short.
    #[test]
    fn what_doesnt_fit_isnt_encoded() {
        let long = "x".repeat(1 << 16);
        for m in [
            Msg::SyncRefused(long.clone()),
            Msg::Done(Err(long)),
            Msg::Log(vec![String::new(); 1 << 16]),
            Msg::Data(vec![0; MAX_MSG]),
        ] {
            assert_eq!(m.encode().unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
        assert_eq!(Msg::Data(vec![0; frame::MAX_FRAME]).encode().unwrap().len(), MAX_MSG);
    }

    /// Whatever bytes come, decoding ends, and what it takes it writes back
    /// the same: every message with each of its bytes changed, and changed
    /// at random (the same each run).
    #[test]
    fn decoding_garbage_is_refused_or_exact() {
        let check = |b: &[u8]| {
            if let Ok(m) = Msg::decode(b) {
                let again = m.encode().unwrap();
                // Settings are written in their own order, without dev=off.
                if !matches!(m, Msg::Config(_)) {
                    assert_eq!(again, b, "{m:?}");
                }
                assert_eq!(Msg::decode(&again).unwrap(), m);
            }
        };
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for (_, bytes) in version_3() {
            for i in 0..bytes.len() {
                for v in [0, 1, 2, 0x7f, 0x80, 0xff, bytes[i] ^ 1, bytes[i].wrapping_add(1)] {
                    let mut b = bytes.clone();
                    b[i] = v;
                    check(&b);
                }
            }
            for _ in 0..2000 {
                let mut b = bytes.clone();
                for _ in 0..=random() % 4 {
                    let at = random() as usize % b.len();
                    b[at] = random() as u8;
                }
                b.truncate(1 + random() as usize % (b.len() + 1));
                check(&b);
            }
        }
    }

    /// A tag not known is kept, whole, for the receiver to skip: later
    /// ones, and those older versions used.
    #[test]
    fn unknown_messages() {
        for tag in [0, 3, 4, 5, 9, 20, 31, 40, 44, 99, 255] {
            let m = Msg::decode(&[tag, 1, 2]).unwrap();
            assert_eq!(m, Msg::Unknown { tag, body: vec![1, 2] });
            assert_eq!(m.since(), None);
        }
    }

    #[test]
    fn frames() {
        let mut b = Vec::new();
        frame::write(&mut b, b"one").unwrap();
        frame::write(&mut b, b"").unwrap();
        let mut r = &b[..];
        assert_eq!(frame::read(&mut r).unwrap(), Some(b"one".to_vec()));
        assert_eq!(frame::read(&mut r).unwrap(), Some(Vec::new()));
        assert_eq!(frame::read(&mut r).unwrap(), None);
        assert!(frame::write(&mut b, &vec![0; frame::MAX_FRAME + 1]).is_err());
    }
}
