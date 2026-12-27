//! The protocol's version, agreed on at the start of each connection.
//!
//! Each end says the newest version it speaks, the Chumby in its `Hello`
//! and neochumbyd in its `Config`, and both then use the lower ([`agree`]):
//!
//! ```text
//! Chumby      Hello { version, name }
//! neochumbyd  Welcome
//! neochumbyd  Config { version, clock, settings }
//! ```
//!
//! An end that speaks nothing as new as [`OLDEST`] is refused, saying so.
//! One from before version 3 can't even say its version: its `Hello` and
//! `Config` had other tags, which decode as [`Msg::Unknown`] here.
//!
//! The `Config` carries neochumbyd's clock too, for a Chumby that has no
//! clock of its own to go by: a Chumby Classic has no battery for one, and
//! its kernel finds no RTC.
//!
//! Each end keeps the version agreed on in its [`Session`], which then
//! sends no message newer than that ([`Msg::since`]). Until the two have
//! agreed, a session is at [`OLDEST`].

use std::io;
use std::time::{Duration, Instant};

use crate::msg::Config;
use crate::{Msg, Name, OLDEST, Session, Settings, VERSION, invalid};

/// The version two ends use: the lower of theirs; an error if that is
/// older than [`OLDEST`].
pub fn agree(ours: u16, theirs: u16) -> io::Result<u16> {
    let v = ours.min(theirs);
    if v < OLDEST { Err(too_old()) } else { Ok(v) }
}

fn too_old() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("the other end speaks a protocol older than version {OLDEST}, the oldest this one does: update it"),
    )
}

/// Whether a session at version `v` may send `msg`.
pub(crate) fn sendable(msg: &Msg, v: u16) -> io::Result<()> {
    match msg.since() {
        Some(since) if since <= v => Ok(()),
        Some(since) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{msg:?} is protocol version {since}; this connection is at {v}"),
        )),
        None => Err(io::Error::new(io::ErrorKind::InvalidInput, "an unknown message is never sent")),
    }
}

/// neochumbyd, first: the Chumby's `Hello`, by `deadline`
/// ([`io::ErrorKind::TimedOut`] if not), and the version agreed on. The
/// name it gives itself, which is only its word: its key says who it is.
pub fn take_hello(s: &mut Session, deadline: Instant) -> io::Result<Name> {
    match s.recv_by(deadline)? {
        Msg::Hello { version, name } => {
            s.set_version(agree(VERSION, version)?);
            Ok(name)
        }
        // Hello, before version 3.
        Msg::Unknown { tag: 0, .. } => Err(too_old()),
        m => Err(invalid(format!("expected Hello, not {m:?}"))),
    }
}

/// neochumbyd, after `Welcome`: the Chumby's settings, its version and its
/// clock.
pub fn config(settings: Settings) -> Msg {
    let clock = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().map(|t| t.as_secs());
    Msg::Config(Config { version: VERSION, clock, settings })
}

/// neochumbyd, after sending [`config`]: the Chumby's first message after
/// it, past any [`Msg::Unknown`]. All of it by `deadline`
/// ([`io::ErrorKind::TimedOut`] if not), so that a Chumby saying nothing
/// doesn't hold the connection.
pub fn after_config(s: &mut Session, deadline: Instant) -> io::Result<Msg> {
    loop {
        match s.recv_by(deadline)? {
            Msg::Unknown { .. } => {}
            m => return Ok(m),
        }
    }
}

/// The Chumby: says `Hello` as `name`, takes `Welcome` and `Config`, each
/// within `wait`, and agrees on the version: what `Config` said. A
/// neochumbyd that doesn't know the Chumby's key answers
/// [`io::ErrorKind::PermissionDenied`].
pub fn hello(s: &mut Session, name: Name, wait: Duration) -> io::Result<Config> {
    s.send(&Msg::Hello { version: VERSION, name })?;
    let mut next = || s.recv_timeout(wait)?.ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut));
    match next()? {
        Msg::Welcome => {}
        Msg::Unpaired => return Err(io::Error::new(io::ErrorKind::PermissionDenied, "no longer paired")),
        m => return Err(invalid(format!("unexpected {m:?}"))),
    }
    let config = match next()? {
        Msg::Config(c) => c,
        // Config, before version 3.
        Msg::Unknown { tag: 9, .. } => return Err(too_old()),
        m => return Err(invalid(format!("unexpected {m:?}"))),
    };
    s.set_version(agree(VERSION, config.version)?);
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Identity;
    use std::net::{TcpListener, TcpStream};
    use std::thread::JoinHandle;

    const WAIT: Duration = Duration::from_secs(5);

    /// A connected pair: the Chumby's session, and neochumbyd's running `f`.
    fn pair<T: Send + 'static>(f: impl FnOnce(Session) -> T + Send + 'static) -> (Session, JoinHandle<T>) {
        let (server, chumby) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let server_key = server.public();
        let t = std::thread::spawn(move || {
            let by = Instant::now() + Duration::from_secs(20);
            f(Session::accept(l.accept().unwrap().0, &server, by, |_| true).unwrap())
        });
        (Session::connect(TcpStream::connect(addr).unwrap(), &chumby, &server_key).unwrap(), t)
    }

    fn settings() -> Settings {
        let mut s = Settings::default();
        (s.start, s.dev) = (Some("wx".parse().unwrap()), true);
        s
    }

    fn den() -> Name {
        "den".parse().unwrap()
    }

    fn by() -> Instant {
        Instant::now() + WAIT
    }

    #[test]
    fn both_ends_agree() {
        let (mut c, t) = pair(|mut s| {
            assert_eq!(take_hello(&mut s, by()).unwrap(), den());
            s.send(&Msg::Welcome).unwrap();
            s.send(&config(settings())).unwrap();
            // Past a newer Chumby's hint.
            (after_config(&mut s, by()).unwrap(), s.version())
        });
        let got = hello(&mut c, den(), WAIT).unwrap();
        assert_eq!((got.version, &got.settings), (VERSION, &settings()));
        // 2026 or later: it says its clock.
        assert!(got.clock.unwrap() > 1_767_225_600);
        assert_eq!(c.version(), VERSION);
        c.send_body(&[200, 1]).unwrap();
        c.send(&Msg::Dev).unwrap();
        assert_eq!(t.join().unwrap(), (Msg::Dev, VERSION));
    }

    #[test]
    fn the_lower_version_is_used_and_too_old_a_one_refused() {
        assert_eq!(agree(7, 5).unwrap(), 5);
        assert_eq!(agree(5, 7).unwrap(), 5);
        assert_eq!(agree(OLDEST, OLDEST).unwrap(), OLDEST);
        assert_eq!(agree(VERSION, OLDEST - 1).unwrap_err().kind(), io::ErrorKind::Unsupported);
        // A newer peer: this end's version.
        let (mut c, t) = pair(|mut s| take_hello(&mut s, by()).map(|_| s.version()));
        c.send(&Msg::Hello { version: VERSION + 9, name: den() }).unwrap();
        assert_eq!(t.join().unwrap().unwrap(), VERSION);
    }

    /// Either end from before version 3 is told apart from a broken one.
    #[test]
    fn a_peer_from_before_version_3_is_refused_saying_so() {
        let (mut c, t) = pair(|mut s| take_hello(&mut s, by()).unwrap_err());
        c.send_body(b"\x00\x00\x03den").unwrap();
        let e = t.join().unwrap();
        assert!(e.kind() == io::ErrorKind::Unsupported && e.to_string().contains("older"), "{e}");

        let (mut c, t) = pair(|mut s| {
            take_hello(&mut s, by()).unwrap();
            s.send(&Msg::Welcome).unwrap();
            s.send_body(b"\x09\x00\x01\x00\x05start\x00\x02wx").unwrap();
        });
        let e = hello(&mut c, den(), WAIT).unwrap_err();
        assert!(e.kind() == io::ErrorKind::Unsupported && e.to_string().contains("older"), "{e}");
        t.join().unwrap();
    }

    #[test]
    fn a_chumby_no_longer_paired_is_told_apart() {
        let (mut c, t) = pair(|mut s| s.send(&Msg::Unpaired).unwrap());
        assert_eq!(hello(&mut c, den(), WAIT).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        t.join().unwrap();
    }

    #[test]
    fn a_chumby_saying_nothing_is_given_up_on() {
        let (_c, t) = pair(|mut s| take_hello(&mut s, Instant::now() + Duration::from_millis(100)).unwrap_err());
        assert_eq!(t.join().unwrap().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn only_what_the_peer_knows_is_sent() {
        assert!(sendable(&Msg::Dev, OLDEST).is_ok());
        assert_eq!(sendable(&Msg::Dev, OLDEST - 1).unwrap_err().kind(), io::ErrorKind::Unsupported);
        let unknown = Msg::Unknown { tag: 200, body: vec![] };
        assert_eq!(sendable(&unknown, VERSION).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }
}
