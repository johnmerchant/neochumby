//! An app's companion: its server half (the manifest's `companion=`), which
//! the paired neochumbyd runs for this Chumby. [`open`] connects to it;
//! frames then go both ways on the [`Link`] it returns, until the companion
//! goes.
//!
//! An app names its own with [`companion!`](crate::companion!), checked
//! against the app's Cargo.toml as it compiles: an app without a
//! `companion`, or without `neochumbyd = "required"` or `"optional"`, does
//! not compile, as neochumbyd would have nothing to run for it.
//!
//! What goes over it is best typed: the app's library crate defines a
//! [`Channel`] that both halves share, and [`Link::typed`] sends and
//! receives its messages, as the companion does with
//! [`neochumby_proto::channel::stdio`]. Each half can send only its own
//! direction's messages, so halves that disagree don't compile.
//!
//! ```ignore
//! let mut link = neochumby::companion::open(neochumby::companion!())?.typed::<my_app::Wx>();
//! link.send(&my_app::Ask::Weather { city: "Paris".into() })?;
//! while let Some(answer) = link.recv()? { /* ... */ }
//! ```
//!
//! An app that wants the frames themselves uses the [`Link`] as it is:
//! [`Link::send`] and [`Link::recv`] carry bytes.
//!
//! # Through the session
//!
//! Apps don't hold the Chumby's key: the session does, and opens the
//! connection for them. An app with a companion gets a socket from the
//! session as NEOCHUMBY_COMPANION, and the session opens the companion of
//! the app it started, named by the app's directory, whatever the app
//! asks for; so an app reaches only its own companion. Run by hand (no
//! session), an app connects itself, with the key, as root.
//!
//! What goes over that socket is a [`Relay`] each way.

use std::fs::File;
use std::io::{self, Read, Write};
use std::marker::PhantomData;
use std::os::fd::{OwnedFd, RawFd};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use neochumby_proto::channel::{self, Channel};
use neochumby_proto::frame::MAX_FRAME;
use neochumby_proto::{Identity, Msg, Name, Session, version};
use neochumby_sys::fd;

use crate::conf::{self, Paired};

/// The variable holding the socket the session gave an app with a
/// companion.
pub const ENV: &str = "NEOCHUMBY_COMPANION";

/// How long connecting to the neochumbyd may take.
const CONNECT: Duration = Duration::from_secs(10);

/// A message between an app and the session about its companion: on the
/// socket, a tag byte, a u32 big-endian length and that many bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Relay {
    /// `o`: the app's: open the companion, closing any open already. The
    /// session's: it is open.
    Open,
    /// `e`, the session's: it can't be opened, and why, for a person.
    Refused(String),
    /// `d`, either way: one frame for, or from, the companion.
    Data(Vec<u8>),
    /// `c`, the session's: the companion has gone; the app's: close it.
    Closed,
}

impl Relay {
    fn parts(&self) -> (u8, &[u8]) {
        match self {
            Relay::Open => (b'o', &[]),
            Relay::Refused(why) => (b'e', why.as_bytes()),
            Relay::Data(frame) => (b'd', frame),
            Relay::Closed => (b'c', &[]),
        }
    }

    /// Both ends are one build's, so anything else is an error.
    fn from_parts(tag: u8, body: &[u8]) -> io::Result<Relay> {
        let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why);
        match (tag, body) {
            (b'o', []) => Ok(Relay::Open),
            (b'e', why) => {
                String::from_utf8(why.to_vec()).map(Relay::Refused).map_err(|_| bad("a refusal that isn't UTF-8"))
            }
            (b'd', frame) => Ok(Relay::Data(frame.to_vec())),
            (b'c', []) => Ok(Relay::Closed),
            _ => Err(bad("not a companion message")),
        }
    }
}

/// An app's companion, as neochumbyd knows it (apps/<app> in the tree).
/// Made only by [`companion!`](crate::companion!).
#[derive(Clone, Copy, Debug)]
pub struct Companion {
    app: &'static str,
}

impl Companion {
    /// For [`companion!`](crate::companion!), which has checked `app`.
    #[doc(hidden)]
    pub const fn __checked(app: &'static str) -> Companion {
        Companion { app }
    }

    /// The app's name: its directory in the tree.
    pub fn app(&self) -> &'static str {
        self.app
    }
}

/// An open companion. Dropping it closes it.
pub struct Link(Inner);

enum Inner {
    Relayed(UnixStream, Inbox),
    Direct(Box<Session>),
}

/// Opens `companion`: through the session if it started this app, or
/// itself, with the key, if not.
pub fn open(companion: Companion) -> io::Result<Link> {
    if let Some(mut sock) = handed_over() {
        write(&mut sock, &Relay::Open)?;
        // Whatever came of a link opened before is read past.
        let mut inbox = Inbox::default();
        loop {
            match inbox.next(&mut sock)? {
                None => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the session has gone")),
                Some(Relay::Open) => return Ok(Link(Inner::Relayed(sock, inbox))),
                Some(Relay::Refused(why)) => return Err(io::Error::other(why)),
                Some(Relay::Data(_) | Relay::Closed) => {}
            }
        }
    }
    let p = conf::paired().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not paired"))?;
    let me = Identity::from_secret(&p.secret)?;
    let app = companion.app.parse().map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    connect(app, &p, &me).map(|s| Link(Inner::Direct(Box::new(s))))
}

impl Link {
    /// Sends the companion one frame, of at most
    /// [`MAX_FRAME`](neochumby_proto::frame::MAX_FRAME) bytes.
    pub fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        match &mut self.0 {
            Inner::Relayed(sock, _) => write(sock, &Relay::Data(frame.to_vec())),
            Inner::Direct(s) => s.send(&Msg::Data(frame.to_vec())),
        }
    }

    /// The companion's next frame, or None once it has gone.
    pub fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        match &mut self.0 {
            Inner::Relayed(sock, inbox) => loop {
                match inbox.next(sock)? {
                    None | Some(Relay::Closed) => return Ok(None),
                    Some(Relay::Data(f)) => return Ok(Some(f)),
                    Some(Relay::Open | Relay::Refused(_)) => {}
                }
            },
            Inner::Direct(s) => loop {
                match s.recv()? {
                    Msg::Data(f) => return Ok(Some(f)),
                    Msg::Closed => return Ok(None),
                    _ => {}
                }
            },
        }
    }

    /// The companion's next frame if one comes within `t`, else None; for
    /// an app that sends while it waits. Once the companion has gone it
    /// fails, with [`io::ErrorKind::BrokenPipe`].
    pub fn recv_timeout(&mut self, t: Duration) -> io::Result<Option<Vec<u8>>> {
        let gone = || io::Error::new(io::ErrorKind::BrokenPipe, "the companion has gone");
        match &mut self.0 {
            Inner::Relayed(sock, inbox) => {
                sock.set_read_timeout(Some(t))?;
                let r = loop {
                    match inbox.next(sock) {
                        Ok(None | Some(Relay::Closed)) => break Err(gone()),
                        Ok(Some(Relay::Data(f))) => break Ok(Some(f)),
                        Ok(Some(Relay::Open | Relay::Refused(_))) => {}
                        // What has come of a message waits in the inbox.
                        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                            break Ok(None);
                        }
                        Err(e) => break Err(e),
                    }
                };
                sock.set_read_timeout(None)?;
                r
            }
            Inner::Direct(s) => match s.recv_timeout(t)? {
                Some(Msg::Data(f)) => Ok(Some(f)),
                Some(Msg::Closed) => Err(gone()),
                _ => Ok(None),
            },
        }
    }

    /// This link, carrying `C`'s messages.
    pub fn typed<C: Channel>(self) -> Typed<C> {
        Typed { link: self, _c: PhantomData }
    }
}

/// An open companion, as the app's end of `C`
/// ([`neochumby_proto::channel`]): what [`Link`] does, a message for each
/// frame. A frame that isn't one of `C`'s fails with
/// [`io::ErrorKind::InvalidData`].
pub struct Typed<C> {
    link: Link,
    _c: PhantomData<fn() -> C>,
}

impl<C: Channel> Typed<C> {
    /// Sends the companion one message.
    pub fn send(&mut self, m: &C::ToCompanion) -> io::Result<()> {
        self.link.send(&channel::encode(m)?)
    }

    /// The companion's next message, or None once it has gone.
    pub fn recv(&mut self) -> io::Result<Option<C::ToApp>> {
        self.link.recv()?.map(|f| channel::decode(&f)).transpose()
    }

    /// The companion's next message if one comes within `t`, as
    /// [`Link::recv_timeout`].
    pub fn recv_timeout(&mut self, t: Duration) -> io::Result<Option<C::ToApp>> {
        self.link.recv_timeout(t)?.map(|f| channel::decode(&f)).transpose()
    }

    /// The link, for frames as they are.
    pub fn into_raw(self) -> Link {
        self.link
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        if let Inner::Relayed(sock, _) = &mut self.0 {
            let _ = write(sock, &Relay::Closed);
        }
    }
}

/// The socket the session gave this process, if it did.
fn handed_over() -> Option<UnixStream> {
    let n: RawFd = std::env::var(ENV).ok()?.parse().ok()?;
    let copy = File::from(fd::handed_over(n)?);
    if !copy.metadata().ok()?.file_type().is_socket() {
        return None;
    }
    Some(UnixStream::from(OwnedFd::from(copy)))
}

/// Connects to the paired neochumbyd, checks its key against the one
/// pinned in `p`, and opens `app`'s companion on it. For the session, and
/// for an app run by hand.
pub fn connect(app: Name, p: &Paired, me: &Identity) -> io::Result<Session> {
    let stream = crate::line::connect(&p.server, p.api_port.get(), CONNECT)?;
    let mut s = Session::connect(stream, me, &p.server_key)?;
    // The settings are the session's business, not the app's.
    version::hello(&mut s, conf::name(), CONNECT).map_err(|e| match e.kind() {
        io::ErrorKind::PermissionDenied => {
            io::Error::new(io::ErrorKind::PermissionDenied, "neochumbyd no longer pairs with this Chumby")
        }
        _ => e,
    })?;
    s.send(&Msg::Open { app })?;
    Ok(s)
}

/// Writes one relay message.
pub fn write(w: &mut impl Write, m: &Relay) -> io::Result<()> {
    let too_long = || io::Error::new(io::ErrorKind::InvalidInput, "frame too long");
    let (tag, body) = m.parts();
    let len = u32::try_from(body.len()).ok().filter(|_| body.len() <= MAX_FRAME).ok_or_else(too_long)?;
    let mut out = Vec::with_capacity(5 + body.len());
    out.push(tag);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(body);
    w.write_all(&out)
}

/// Relay messages as they come off a stream, which may hand them over in
/// pieces (and, if it doesn't wait, none at all for now).
#[derive(Default)]
pub struct Inbox {
    buf: Vec<u8>,
}

impl Inbox {
    /// The next message; None at the end of the stream. A stream that
    /// doesn't wait fails with [`io::ErrorKind::WouldBlock`] if a whole one
    /// hasn't come, keeping what has for the next call.
    pub fn next(&mut self, r: &mut impl Read) -> io::Result<Option<Relay>> {
        loop {
            if let Some(m) = self.take()? {
                return Ok(Some(m));
            }
            let mut chunk = [0u8; 4096];
            match r.read(&mut chunk) {
                Ok(0) => return Ok(None),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn take(&mut self) -> io::Result<Option<Relay>> {
        let Some((&tag, rest)) = self.buf.split_first() else { return Ok(None) };
        let Some(len) = rest.first_chunk::<4>() else { return Ok(None) };
        let n = u32::from_be_bytes(*len) as usize;
        if n > MAX_FRAME {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too long"));
        }
        if self.buf.len() < 5 + n {
            return Ok(None);
        }
        let m = Relay::from_parts(tag, &self.buf[5..5 + n]);
        self.buf.drain(..5 + n);
        m.map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_come_whole_however_the_stream_cuts_them() {
        let mut bytes = Vec::new();
        let all = [Relay::Open, Relay::Refused("not paired".into()), Relay::Data(b"hello".to_vec()), Relay::Closed];
        for m in &all {
            write(&mut bytes, m).unwrap();
        }
        assert_eq!(&bytes[..5], b"o\0\0\0\0");
        let (mut r, mut inbox) = (Trickle(&bytes), Inbox::default());
        for m in all {
            assert_eq!(inbox.next(&mut r).unwrap(), Some(m));
        }
        assert_eq!(inbox.next(&mut r).unwrap(), None);
    }

    /// Hands over at most three bytes a read.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let n = b.len().min(3).min(self.0.len());
            b[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn a_long_frame_is_refused() {
        assert!(write(&mut Vec::new(), &Relay::Data(vec![0; MAX_FRAME + 1])).is_err());
        let mut bytes = vec![b'd'];
        bytes.extend_from_slice(&(MAX_FRAME as u32 + 1).to_be_bytes());
        assert!(Inbox::default().next(&mut &bytes[..]).is_err());
    }

    #[test]
    fn what_is_no_message_is_refused() {
        for bytes in [&b"x\0\0\0\0"[..], b"o\0\0\0\x01a", b"c\0\0\0\x01a", b"e\0\0\0\x01\xff"] {
            let e = Inbox::default().next(&mut &bytes[..]).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{bytes:?}");
        }
    }
}
