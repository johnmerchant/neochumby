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
//! owner set `dev=on`, [`Msg::Tap`] and [`Msg::Button`].
//!
//! The protocol has a [`VERSION`], agreed on as each connection starts
//! ([`version`]), so that each end keeps working with the other's older
//! builds. A Chumby's settings travel as [`Msg::Config`]'s pairs and are
//! read as [`Settings`]. What an app and its companion say to each other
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
mod msg;
#[cfg(not(target_family = "wasm"))]
pub mod mux;
#[cfg(not(target_family = "wasm"))]
pub mod pq;
pub mod server;
pub mod settings;
#[cfg(not(target_family = "wasm"))]
pub mod version;
pub use msg::{Msg, SyncEntry};
pub use server::Server;
pub use settings::Settings;

/// The newest protocol version this build speaks. Version 0 is the
/// protocol from before versions were numbered; [`version`] has how two
/// ends agree on one, and [`Msg`] what each version added.
///
/// - 1: [`Msg::Version`]; and [`Msg::Unknown`] in place of an error for a
///   tag not known, skipped where [`Msg`] says.
/// - 2: [`Msg::SyncNow`]; and pairing's messages gone (tags 3, 4 and 5).
pub const VERSION: u16 = 2;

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
        let key = hex(s.peer());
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

/// What names an [`Identity`]'s public key: its SHA-256.
pub type PublicKey = [u8; 32];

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

/// The inverse of [`hex`].
pub fn unhex(s: &str) -> io::Result<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return Err(invalid("odd-length hex"));
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2).unwrap_or("x"), 16).map_err(|_| invalid("not hex")))
        .collect()
}

/// A public key from its [`hex`].
pub fn unhex_key(s: &str) -> io::Result<PublicKey> {
    unhex(s)?.try_into().map_err(|_| invalid("not a 32-byte key"))
}

/// A Chumby's name, as it is registered and as its AirPlay receiver is called:
/// 1 to 32 of a-z, 0-9, '_' and '-'.
pub fn valid_name(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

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
        c.send(&Msg::Hello { name: "kitchen_chumby".into() }).unwrap();
        assert_eq!(s.recv().unwrap(), Msg::Hello { name: "kitchen_chumby".into() });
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
        c.send(&Msg::Hello { name: "den".into() }).unwrap();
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
        assert_eq!(unhex_key(&hex(&id.public())).unwrap(), id.public());
        assert!(valid_name("kitchen_chumby") && !valid_name("Kitchen") && !valid_name(""));
    }

    #[test]
    fn messages_round_trip() {
        for m in [
            Msg::Hello { name: "a".into() },
            Msg::Welcome,
            Msg::Unpaired,
            Msg::SyncNow,
            Msg::Open { app: "airplay".into() },
            Msg::Data(vec![1, 2, 3]),
            Msg::Closed,
            Msg::Config(vec![]),
            Msg::Config(vec![("start".into(), "wx".into()), ("dev".into(), "on".into())]),
            Msg::SyncHave { live: [3; 32] },
            Msg::SyncUpToDate,
            Msg::SyncWant,
            Msg::SyncManifest { entries: vec![], last: true },
            Msg::SyncManifest {
                entries: vec![
                    SyncEntry { path: "neochumby".into(), size: 1 << 33, sha256: [1; 32] },
                    SyncEntry { path: "apps/home/manifest".into(), size: 0, sha256: [0xff; 32] },
                ],
                last: false,
            },
            Msg::SyncFile(SyncEntry { path: "apps/doom/doom1.wad".into(), size: 4196020, sha256: [9; 32] }),
            Msg::SyncData(vec![0; 1000]),
            Msg::SyncEnd,
            Msg::SyncDone { ok: false, detail: "no space".into() },
            Msg::SyncProgress { done: 1 << 20, total: 512 << 20 },
            Msg::Dev,
            Msg::Log(vec![]),
            Msg::Log(vec!["neochumby: opening home".into(), String::new(), "ünïcode".into()]),
            Msg::Restart,
            Msg::Shot,
            Msg::Screen { width: 320, height: 240 },
            Msg::Screen { width: 0, height: 0 },
            Msg::Tap { x: 0, y: 0, hold_ms: 0 },
            Msg::Tap { x: 319, y: 239, hold_ms: dev::MAX_HOLD_MS },
            Msg::Button { down: true },
            Msg::Button { down: false },
            Msg::Done { ok: true, why: String::new() },
            Msg::Done { ok: false, why: "dev is off".into() },
        ] {
            assert_eq!(Msg::decode(&m.encode()).unwrap(), m);
        }
        assert_eq!(Msg::decode(&[200]).unwrap(), Msg::Unknown { tag: 200, body: vec![] });
        assert!(Msg::decode(&[0, 9, 0]).is_err());
        assert!(Msg::decode(&[9, 0, 1]).is_err());
        assert!(Msg::decode(&[10, 0]).is_err(), "short hash");
        assert!(Msg::decode(&[13, 2, 0, 0]).is_err(), "a flag is 0 or 1");
        assert!(Msg::decode(&[16, 0]).is_err());
        assert!(Msg::decode(&[18, 0, 0, 0, 0, 0, 0, 0, 1]).is_err(), "short");
        // Short, long, and a count with too few lines.
        assert!(Msg::decode(&[36, 1, 64, 0]).is_err());
        assert!(Msg::decode(&[34, 0]).is_err());
        assert!(Msg::decode(&[33, 0, 2, 0, 1, b'x']).is_err());
        // The dev tags, where #10's sync messages don't reach.
        assert_eq!(Msg::Dev.encode(), [32]);
        assert_eq!(Msg::Shot.encode(), [35]);
        assert_eq!(Msg::Tap { x: 1, y: 2, hold_ms: 3 }.encode(), [37, 0, 1, 0, 2, 0, 3]);
        assert_eq!(Msg::Button { down: true }.encode(), [38, 1]);
        // Input: short, long, a hold past the limit, a bool that isn't one.
        assert!(Msg::decode(&[37, 0, 1, 0, 2, 0]).is_err());
        assert!(Msg::decode(&[37, 0, 1, 0, 2, 0, 3, 0]).is_err());
        let over = (dev::MAX_HOLD_MS + 1).to_be_bytes();
        assert!(Msg::decode(&[37, 0, 1, 0, 2, over[0], over[1]]).is_err());
        assert!(Msg::decode(&[38]).is_err());
        assert!(Msg::decode(&[38, 2]).is_err());
        assert!(Msg::decode(&[38, 1, 0]).is_err());
        assert!(Msg::decode(&[39, 1]).is_err());
        assert!(Msg::decode(&[39, 7, 0, 0]).is_err());
        assert!(Msg::decode(&[39, 0, 0, 2, b'x']).is_err());
    }

    /// Every message of version 0 as that version encodes it, byte for
    /// byte: deployed peers decode these, and send them, so they never
    /// change.
    fn version_0() -> Vec<(Msg, Vec<u8>)> {
        let e = |p: &str, size: u64, h: u8| SyncEntry { path: p.into(), size, sha256: [h; 32] };
        let entry = |p: &[u8], size: u64, h: u8| {
            [&(p.len() as u16).to_be_bytes()[..], p, &size.to_be_bytes(), &[h; 32]].concat()
        };
        vec![
            (Msg::Hello { name: "den".into() }, b"\x00\x00\x03den".to_vec()),
            (Msg::Welcome, vec![1]),
            (Msg::Unpaired, vec![2]),
            (Msg::Open { app: "logs".into() }, b"\x06\x00\x04logs".to_vec()),
            (Msg::Data(vec![9, 8]), vec![7, 9, 8]),
            (Msg::Closed, vec![8]),
            (
                Msg::Config(vec![("start".into(), "wx".into()), ("dev".into(), "on".into())]),
                b"\x09\x00\x02\x00\x05start\x00\x02wx\x00\x03dev\x00\x02on".to_vec(),
            ),
            (Msg::SyncHave { live: [3; 32] }, [&[10][..], &[3; 32]].concat()),
            (Msg::SyncUpToDate, vec![11]),
            (Msg::SyncWant, vec![12]),
            (
                Msg::SyncManifest { entries: vec![e("a", 1, 2)], last: true },
                [&[13, 1, 0, 1][..], &entry(b"a", 1, 2)].concat(),
            ),
            (Msg::SyncFile(e("b", 5, 6)), [&[14][..], &entry(b"b", 5, 6)].concat()),
            (Msg::SyncData(vec![1]), vec![15, 1]),
            (Msg::SyncEnd, vec![16]),
            (Msg::SyncDone { ok: true, detail: "ok".into() }, b"\x11\x01\x00\x02ok".to_vec()),
            (Msg::SyncProgress { done: 1, total: 2 }, [&[18][..], &1u64.to_be_bytes(), &2u64.to_be_bytes()].concat()),
            (Msg::Dev, vec![32]),
            (Msg::Log(vec!["a".into()]), vec![33, 0, 1, 0, 1, b'a']),
            (Msg::Restart, vec![34]),
            (Msg::Shot, vec![35]),
            (Msg::Screen { width: 320, height: 240 }, vec![36, 1, 64, 0, 240]),
            (Msg::Tap { x: 1, y: 2, hold_ms: 3 }, vec![37, 0, 1, 0, 2, 0, 3]),
            (Msg::Button { down: true }, vec![38, 1]),
            (Msg::Done { ok: false, why: "no".into() }, b"\x27\x00\x00\x02no".to_vec()),
        ]
    }

    #[test]
    fn version_0_encodings_are_pinned() {
        for (m, bytes) in version_0() {
            assert_eq!(m.since(), Some(0), "{m:?}");
            assert_eq!(m.encode(), bytes, "{m:?}");
            assert_eq!(Msg::decode(&bytes).unwrap(), m);
        }
    }

    /// A version-0 neochumbyd's decoder refuses a Hello with anything
    /// after the name, and any tag it doesn't know: why a Chumby says its
    /// version only after neochumbyd has said its own (crate::version).
    /// Hello is as version 0 sends it, and so is all a new Chumby sends
    /// before then.
    #[test]
    fn hello_is_as_version_0_sends_it() {
        let hello = b"\x00\x00\x06lounge".to_vec();
        assert_eq!(Msg::decode(&hello).unwrap(), Msg::Hello { name: "lounge".into() });
        assert_eq!(Msg::Hello { name: "lounge".into() }.encode(), hello);
        // This decoder, as the version-0 one did, refuses bytes after the name.
        assert!(Msg::decode(&[hello, vec![0, 1]].concat()).is_err());
    }

    /// What a new neochumbyd sends a version-0 Chumby is only version-0
    /// messages, `Config` with two pairs more (its version and its clock):
    /// decoded by version 0's format, which takes any pairs.
    #[test]
    fn config_with_the_version_is_version_0s_format() {
        let s = Settings { start: Some("wx".into()), ..Default::default() };
        let m = version::config(&s);
        assert_eq!(m.since(), Some(0));
        let e = m.encode();
        let head = b"\x09\x00\x03\x00\x05start\x00\x02wx\x00\x0dproto.version\x00\x012\x00\x0bproto.clock\x00";
        assert!(e.starts_with(head), "{e:?}");
        assert_eq!(Msg::decode(&e).unwrap(), m);
    }

    #[test]
    fn version_2() {
        assert_eq!(Msg::SyncNow.since(), Some(2));
        assert_eq!(Msg::SyncNow.encode(), [41]);
        assert_eq!(Msg::decode(&[41]).unwrap(), Msg::SyncNow);
        // Pairing's tags are unknown now.
        for tag in [3, 4, 5] {
            assert_eq!(Msg::decode(&[tag, 0]).unwrap(), Msg::Unknown { tag, body: vec![0] });
        }
    }

    #[test]
    fn version_1() {
        assert_eq!(Msg::Version(1).since(), Some(1));
        assert_eq!(Msg::Version(1).encode(), [40, 0, 1]);
        assert_eq!(Msg::decode(&[40, 0, 1]).unwrap(), Msg::Version(1));
        assert!(Msg::decode(&[40, 0]).is_err());
        assert!(Msg::decode(&[40, 0, 1, 0]).is_err());
    }

    /// A tag not known is kept, whole, for the receiver to skip; a known
    /// tag's bad body is still an error.
    #[test]
    fn unknown_messages() {
        for tag in [19, 31, 42, 99, 255] {
            let m = Msg::decode(&[tag, 1, 2]).unwrap();
            assert_eq!(m, Msg::Unknown { tag, body: vec![1, 2] });
            assert_eq!(m.since(), None);
            assert_eq!(m.encode(), [tag, 1, 2]);
        }
        assert!(Msg::decode(&[1, 0]).is_err());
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
