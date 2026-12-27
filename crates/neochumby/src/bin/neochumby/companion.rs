//! Companions, opened by the session for the apps it runs
//! (neochumby::companion has the relay's messages). The key stays with the
//! session: an app gets a socket, and the session opens the companion of
//! the app it started, named by the app's directory, whatever it asks for.
//!
//! Each app with a companion has a thread relaying for it, which ends when
//! the app's end of the socket closes.

use std::io;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use neochumby::companion::{self, Inbox, Relay};
use neochumby::conf;
use neochumby_proto::{Identity, Msg, Name, Session};
use neochumby_sys::fd;

/// While a companion is open: how long each side is waited on before the
/// other is looked at.
const POLL: Duration = Duration::from_millis(20);

/// A socket for an app named `app`: the session's end, which this relays
/// for in a thread of its own, and the end to give the app.
pub fn relay(app: &Name) -> io::Result<UnixStream> {
    let (mine, theirs) = UnixStream::pair()?;
    fd::set_cloexec(mine.as_fd(), true)?;
    fd::set_cloexec(theirs.as_fd(), true)?;
    let app = app.clone();
    std::thread::spawn(move || {
        let mut relay = Relaying { app: &app, sock: mine, inbox: Inbox::default(), open: None };
        if let Err(e) = relay.run() {
            eprintln!("neochumby: {app}'s companion: {e}");
        }
    });
    Ok(theirs)
}

struct Relaying<'a> {
    app: &'a Name,
    sock: UnixStream,
    inbox: Inbox,
    open: Option<Session>,
}

impl Relaying<'_> {
    /// Relays until the app's end closes.
    fn run(&mut self) -> io::Result<()> {
        loop {
            // With nothing open, only the app can say anything.
            self.sock.set_nonblocking(self.open.is_some())?;
            let m = match self.inbox.next(&mut self.sock) {
                Ok(None) => return Ok(()),
                Ok(Some(m)) => Some(m),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => None,
                Err(e) => return Err(e),
            };
            match m {
                Some(Relay::Open) => {
                    self.open = None;
                    match self.connect() {
                        Ok(s) => {
                            self.open = Some(s);
                            self.send(&Relay::Open)?;
                        }
                        Err(e) => self.send(&Relay::Refused(e.to_string()))?,
                    }
                }
                Some(Relay::Data(f)) => {
                    if let Some(s) = &mut self.open
                        && s.send(&Msg::Data(f)).is_err()
                    {
                        self.gone()?;
                    }
                }
                Some(Relay::Closed) => self.open = None,
                // The session's to say, not an app's.
                Some(Relay::Refused(_)) => {}
                None => self.pass_on()?,
            }
        }
    }

    fn connect(&self) -> io::Result<Session> {
        let p = conf::paired().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not paired"))?;
        let me = Identity::from_secret(&p.secret)?;
        companion::connect(self.app.clone(), &p, &me)
    }

    /// Passes on what the companion has sent, if anything comes soon.
    fn pass_on(&mut self) -> io::Result<()> {
        let Some(s) = &mut self.open else { return Ok(()) };
        match s.recv_timeout(POLL) {
            Ok(Some(Msg::Data(f))) => self.send(&Relay::Data(f)),
            Ok(Some(Msg::Closed)) | Err(_) => self.gone(),
            // Nothing else is the app's: a newer neochumbyd's
            // `Msg::Unknown` is skipped.
            Ok(Some(_)) | Ok(None) => Ok(()),
        }
    }

    /// The companion has gone: tells the app.
    fn gone(&mut self) -> io::Result<()> {
        self.open = None;
        self.send(&Relay::Closed)
    }

    /// Writes to the app, waiting for room: an app that stops reading
    /// holds up only its own companion.
    fn send(&mut self, m: &Relay) -> io::Result<()> {
        self.sock.set_nonblocking(false)?;
        companion::write(&mut self.sock, m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpaired_an_open_is_refused() {
        let mut sock = relay(&"airplay".parse().unwrap()).unwrap();
        companion::write(&mut sock, &Relay::Data(b"to no one".to_vec())).unwrap();
        companion::write(&mut sock, &Relay::Open).unwrap();
        let answer = Inbox::default().next(&mut sock).unwrap().unwrap();
        assert_eq!(answer, Relay::Refused("not paired".into()));
    }
}
