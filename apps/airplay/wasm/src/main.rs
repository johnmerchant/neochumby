//! A frontend for AirPlay built as WebAssembly: the same now-playing
//! screen as AirPlay's own (apps/airplay/src/frontend.rs), run by the wasm
//! runner. The runner makes the connection to AirPlay's service before
//! this starts, if the owner approved it, and it's a stream like any other
//! (neochumby_guest::service). Touches come as mouse reports on stdin. It
//! exits on its [x] (or `q`), and the session opens the start app.

use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::time::Instant;

use neochumby_airplay::screen::{self, Action, Grid, Input, Inputs};
use neochumby_airplay_proto::frontend::{NowPlaying, ToFrontend, ToService};
use neochumby_airplay_proto::{APP, Play, Reader, Received, send};
use neochumby_guest::service;

/// The terminal: 320 by 240 in the manifest's Spleen 6x12.
const SIZE: (u16, u16) = (53, 20);
/// How often the screen is drawn while playing, for the time and the bar,
/// and otherwise.
const TICK_MS: i32 = 500;
const IDLE_MS: i32 = 5000;

fn run() -> io::Result<()> {
    let layout = screen::layout(SIZE.0, SIZE.1);
    let mut out = io::stdout().lock();
    out.write_all(screen::START.as_bytes())?;
    out.flush()?;

    let mut svc = service::connection();
    let mut open = true;
    let mut reader = Reader::default();
    let mut np = NowPlaying::default();
    let mut inputs = Inputs::default();
    let mut shown: Option<Grid> = None;
    let mut buf = [0u8; 256];
    loop {
        while open {
            match reader.next::<ToFrontend>(&mut svc) {
                Ok(Some(Received::Message(m))) => np.apply(m, Instant::now()),
                // From a newer service.
                Ok(Some(Received::Unknown)) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Ok(None) | Err(_) => open = false,
            }
        }
        // The service has gone (it was restarted, say), and only a new
        // start of this app connects again. One that never said anything
        // isn't ours to ask for: shown as not connected.
        if !open && np.version.is_some() {
            neochumby_guest::log("AirPlay's service has closed: opening again");
            neochumby_guest::open(APP);
            break;
        }

        let grid = screen::draw(&np, Instant::now(), &layout, open);
        let diff = grid.diff(shown.as_ref());
        if !diff.is_empty() {
            out.write_all(diff.as_bytes())?;
            out.flush()?;
        }
        shown = Some(grid);

        if !service::wait(if np.state.play == Play::Playing { TICK_MS } else { IDLE_MS }).stdin {
            continue;
        }
        let n = io::stdin().read(&mut buf)?;
        if n == 0 {
            // The terminal has closed: the session is ending this app.
            return Ok(());
        }
        let mut close = false;
        for input in inputs.push(&buf[..n]) {
            let action = match input {
                Input::Tap { col, row } => layout.hit(&np, col, row),
                Input::Key(c) => screen::key(c),
            };
            match action {
                Some(Action::Close) => close = true,
                Some(Action::Control(c)) => {
                    neochumby_guest::log(&format!("{c:?}"));
                    if let Err(e) = send(&mut svc, &ToService::Control(c)) {
                        neochumby_guest::log(&format!("AirPlay's service: {e}"));
                    }
                }
                None => {}
            }
        }
        if close {
            break;
        }
    }
    out.write_all(screen::END.as_bytes())?;
    out.flush()
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            neochumby_guest::log(&e.to_string());
            ExitCode::FAILURE
        }
    }
}
