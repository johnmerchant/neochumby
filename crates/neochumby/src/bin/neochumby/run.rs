//! The session's loop: one app in front at a time, full-screen.
//!
//! It opens the start app (start.rs). When the app in front asks, over its
//! request pipe, for another app, and exits, the session does that next. When it exits without asking, the session goes back to
//! the start app. The start app is meant to keep running: if it exits
//! without asking five times within a minute, `home` becomes the start app
//! instead, and if that's `home` already, the session ends: a reboot is the way
//! on from there. An app with a frontend the owner approved is opened as that
//! frontend, whoever asks for it (frontend.rs).
//!
//! The escape hatch (a touch held in the top-left corner) ends whatever is
//! in front, with its process group, and opens `home`, even if the start
//! app is another one.
//!
//! The apps' services run alongside (services.rs). A service's request ends
//! the app in front first, so the session takes it only:
//! - over the start app from any service, but over any other app only from
//!   the start app's service, so services don't fight over the screen;
//! - when the app in front doesn't say `interrupt = false` (games);
//! - not after the escape hatch, until an app is opened by hand (asked for
//!   by the app in front), so a service can't trap the Chumby in an app
//!   gone wrong;
//! - not once the app in front has asked for something itself: it's
//!   leaving, and what it asked for wins.
//!
//! Services are looked after in the same loop, so while the session waits
//! on an app (ending it, up to `patience`, or the pause after the start
//! app failed), services wait to be restarted and their requests to be
//! read.
//!
//! The top button belongs to the session (button.rs). Unless the app in
//! front has the button (`button = true`), a press goes to the start app:
//! as a `button` line on its pipe when it's in front, else (or if the line
//! can't be written) by opening it with NEOCHUMBY_REASON=button.
//!
//! The start app, in front, and its service may ask for `player pause`,
//! `resume` or `toggle`. The session passes it on to the default
//! player's service (player.rs) as `pause` or `resume`, keeping which it last
//! sent for `toggle` (playing, at first). It's not a request to leave: the
//! app carries on. From any other app or service it's refused.
//!
//! When a service exits, the session mutes the speaker and puts back the
//! volume the Chumby booted with (neochumby::audio), so a service that dies
//! while playing can't leave it on; unless another live process holds the
//! speaker (the handover's claim), whose playing is left alone.
//!
//! Besides `speaker`, two more requests don't end the app that asks:
//! - `play <url>` and `play off`, from an app with `speaker` access: the
//!   session plays the stream with the Chumby's own player, as root, and
//!   stops it when that app's exec or service (whichever asked) ends, when
//!   another process takes the speaker (the handover: the newest player
//!   wins), when another app plays, and as the session ends;
//! - `brightness <n>`, from the start app or its service: the backlight.
//!   The session puts back the boot's level as it ends.
//!
//! An app with `storage` gets its directory (storage.rs). One whose
//! directory has grown over its limit is ended, as the network check ends
//! one.
//!
//! With a transition chosen (transition.rs), each switch after the first
//! app is animated: the screen is held in the overlay as one app leaves,
//! the next is opened beneath it, and the transition plays while the loop
//! watches the new app as usual. Whatever it does next stops the
//! transition first.
//!
//! A restart asked by neochumbyd (devlink.rs) ends whatever is in front as
//! the escape hatch does, closes the button, stops the services and puts
//! the speaker back, and the loop returns for the
//! session to start again.

use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::{Duration, Instant};

use neochumby::apps::{App, Word};
use neochumby::session::{Notice, Pipe, Player, Reason, Request, StreamUrl};

use neochumby_sys::jail::Process;
use neochumby_sys::process::exited;

use crate::button::Edges;
use crate::child;
use crate::frontend;
use crate::jail::{self, Role};
use crate::network;
use crate::services::{Backoff, Services};
use crate::start;
use crate::storage;
use crate::terminal::Terminal;
use crate::transition::Transitions;

/// What the session needs of the Chumby itself.
pub trait Device {
    /// Whether the escape hatch was used since the last call.
    fn escaped(&mut self) -> bool;
    /// Mutes the speaker and puts back the volume the Chumby booted with,
    /// waiting up to `wait` for the volume to be set.
    fn reset_speaker(&mut self, wait: Duration);
    /// Sets the master volume to `volume` and unmutes, for a jailed app
    /// that asked (`speaker <volume>`).
    fn unmute(&mut self, volume: u32);
    /// The live process holding the speaker (neochumby::audio), if one
    /// does.
    fn speaker_holder(&self) -> Option<u32>;
    /// Whether the top button is down now; None if the session hasn't got
    /// it.
    fn button(&mut self) -> Option<bool>;
    /// The top button's open file, to hand to an app with `button = true`.
    fn button_fd(&self) -> Option<RawFd>;
    /// Closes the top button, as the session ends.
    fn close_button(&mut self);

    /// A terminal for `app`, which runs in text mode: its helper, and the
    /// far end for the app's stdin and stdout. None: the app runs with
    /// the session's own (as in tests).
    fn terminal(&mut self, _app: &App) -> std::io::Result<Option<(Terminal, std::fs::File)>> {
        Ok(None)
    }

    /// Whether a restart was asked for since the last call.
    fn restart(&mut self) -> bool {
        false
    }

    /// Sets the backlight to `level`, or with None puts back the level the
    /// Chumby booted with.
    fn brightness(&mut self, level: Option<u32>);
    /// Plays the stream at `url` with the Chumby's own player, or with None
    /// stops it, without waiting.
    fn play(&mut self, url: Option<&str>);
    /// The process group of the live process holding the speaker, if one
    /// does.
    fn speaker_group(&self) -> Option<u32>;
    /// Where the apps' directories are (storage.rs).
    fn storage_base(&self) -> PathBuf {
        PathBuf::from(storage::BASE)
    }
    /// Where they are kept across boots, if at all.
    fn storage_keep(&self) -> Option<PathBuf> {
        neochumby::conf::stick_mounted().then(|| PathBuf::from(storage::KEEP))
    }
}

/// Why the loop ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// Nothing is left to run: `home` keeps failing.
    GaveUp,
    Restart,
}

pub struct Timing {
    /// How often the session looks at what it runs.
    pub tick_ms: u32,
    /// How long an app that asked for something has to exit.
    pub grace: Duration,
    /// Between SIGTERM and SIGKILL, when the session ends an app.
    pub patience: Duration,
    /// The pause before starting the start app again after it failed.
    pub retry: Duration,
    /// The waits before starting a service again (services.rs).
    pub service_backoff: Backoff,
    /// Between SIGTERM and SIGKILL, when the session stops the services.
    pub service_patience: Duration,
    /// The least time between opening one app and the next, so two apps
    /// that open each other and exit at once can't spin.
    pub min_gap: Duration,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing {
            tick_ms: 50,
            grace: Duration::from_secs(5),
            patience: Duration::from_secs(2),
            retry: Duration::from_secs(1),
            service_backoff: Backoff::new(Duration::from_secs(1), Duration::from_secs(60)),
            service_patience: Duration::from_secs(5),
            min_gap: Duration::from_millis(500),
        }
    }
}

/// How long putting the volume back may take as the session ends.
const SPEAKER_WAIT: Duration = Duration::from_secs(3);

/// Five failures of the start app within this long: it can't start.
const FAILURES: usize = 5;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// How many lines an app may write that the session doesn't know before
/// they stop being logged.
const LOGGED_UNKNOWN: u32 = 3;

/// What the session does next.
#[derive(Clone, Copy, Debug)]
enum Next<'a> {
    /// Opens the app, telling it why (NEOCHUMBY_REASON) if there's a reason.
    Open(&'a App, Option<Reason>),
    GiveUp,
    Restart,
}

/// The app in front.
struct Front<'a> {
    app: &'a App,
    child: Process,
    pipe: Pipe,
    /// What it asked for, and when it first asked.
    asked: Option<(Next<'a>, Instant)>,
    /// Lines it wrote that the session doesn't know.
    unknown: u32,
    /// Its terminal, in text mode.
    terminal: Option<Terminal>,
}

pub struct Session<'a, D: Device> {
    apps: &'a [App],
    root: &'a Path,
    start: &'a App,
    /// The default player, if there is one (player.rs).
    player: Option<&'a App>,
    /// Whether the player was last told to resume (or never told): what
    /// `player toggle` turns around.
    playing: bool,
    device: D,
    timing: Timing,
    failures: Vec<Instant>,
    services: Services<'a>,
    /// Since the escape hatch: services' requests are refused until an app
    /// is opened by hand.
    suppressed: bool,
    last_open: Option<Instant>,
    button: Edges,
    /// The app, as its exec or its service, that the session unmuted the
    /// speaker for: only its `speaker off` mutes it again (a player that
    /// yielded may say so after the next one asked), and when it goes the
    /// speaker is put back.
    speaker_by: Option<(&'a str, Role)>,
    /// The app, as its exec or its service, that the session plays a
    /// stream for.
    playing_by: Option<(&'a str, Role)>,
    /// The session set the backlight, so puts it back at the end.
    lit: bool,
    /// When to look for apps on the network without `network`.
    network: network::Watch,
    /// The transition, if one was chosen and the screen can show it.
    transitions: Option<Transitions>,
}

/// Whether the service of the app `from` may replace `front` in front;
/// why not, if it may not.
pub fn may_interrupt(from: &str, start: &str, front: &App, suppressed: bool) -> Result<(), &'static str> {
    if front.name != start && from != start {
        Err("only the start app's service may, over an app other than the start app")
    } else if !front.interrupt {
        Err("the app in front says interrupt = false")
    } else if suppressed {
        Err("not since the escape hatch, until an app is opened by hand")
    } else {
        Ok(())
    }
}

impl<'a, D: Device> Session<'a, D> {
    /// `core` are the session's own services (services.rs), beside the
    /// apps'; `player` is the default player.
    pub fn new(
        apps: &'a [App],
        core: &'a [App],
        root: &'a Path,
        start: &'a App,
        player: Option<&'a App>,
        device: D,
        timing: Timing,
    ) -> Session<'a, D> {
        let mut services = Services::new(
            apps,
            core,
            root,
            device.storage_base(),
            player.map(|m| m.name.as_str()),
            timing.service_backoff,
        );
        services.storage.keep_in(device.storage_keep());
        Session {
            apps,
            root,
            start,
            player,
            playing: true,
            device,
            timing,
            failures: Vec::new(),
            last_open: None,
            services,
            suppressed: false,
            button: Edges::default(),
            speaker_by: None,
            playing_by: None,
            lit: false,
            network: network::Watch::new(),
            transitions: None,
        }
    }

    /// Animates each switch between apps with `t`.
    pub fn transitions(mut self, t: Option<Transitions>) -> Session<'a, D> {
        self.transitions = t;
        self
    }

    /// Runs apps, and the services, until a restart, or `home` keeps
    /// failing. Either way, the button is closed, the services stopped and the speaker put
    /// back first.
    pub fn run(mut self) -> Ended {
        let mut next = Next::Open(self.start, None);
        // The app that was in front last, for the transition.
        let mut last: Option<&'a App> = None;
        loop {
            let (app, reason) = match next {
                Next::Open(app, reason) => (app, reason),
                Next::GiveUp => {
                    eprintln!("neochumby: the session ends");
                    return self.end(Ended::GaveUp);
                }
                Next::Restart => {
                    eprintln!("neochumby: restarting");
                    return self.end(Ended::Restart);
                }
            };
            // The screen as `last` left it, held until `app` has drawn.
            let covered = last.zip(self.transitions.as_mut()).and_then(|(l, t)| t.cover(&l.name));
            if let Some(gap) = self.last_open.and_then(|t| self.timing.min_gap.checked_sub(t.elapsed())) {
                neochumby::sleep_ms(gap.as_millis() as u32);
            }
            self.last_open = Some(Instant::now());
            last = Some(app);
            next = match self.open(app, reason) {
                Ok(mut front) => {
                    let terminal = front.terminal.take();
                    let playing = covered.zip(self.transitions.as_ref()).map(|(c, t)| c.play(t, &app.name));
                    let next = self.watch(front);
                    // Stopped, if it's still playing, before anything else.
                    drop(playing);
                    // Gone with whatever it started (watch ends the whole
                    // group), so its terminal has closed.
                    if let Some(t) = terminal {
                        t.finish();
                    }
                    // It has gone, with whatever it started.
                    if self.speaker_by == Some((app.name.as_str(), Role::Front)) {
                        self.speaker_by = None;
                        self.device.reset_speaker(Duration::ZERO);
                    }
                    if self.playing_by == Some((app.name.as_str(), Role::Front)) {
                        self.stop_playing("it has gone");
                    }
                    next
                }
                Err(e) => {
                    eprintln!("neochumby: {}: {e}", app.name);
                    self.failed(app)
                }
            };
        }
    }

    /// Closes the button, stops the services and, everything that could
    /// play having stopped, puts the speaker back, before the session
    /// exits or starts again.
    fn end(mut self, why: Ended) -> Ended {
        // Every way out of watch() has ended the app in front and its whole
        // process group (child::end), so no copy of the button is left.
        // Closed before the session replaces itself and opens it again.
        self.device.close_button();
        self.services.stop(self.timing.service_patience);
        self.services.storage.keep_now();
        self.stop_playing("the session is ending");
        if self.lit {
            self.device.brightness(None);
        }
        self.device.reset_speaker(SPEAKER_WAIT);
        why
    }

    fn open(&mut self, app: &'a App, reason: Option<Reason>) -> std::io::Result<Front<'a>> {
        let exe = app.exec.as_ref().ok_or_else(|| std::io::Error::other("no exec"))?;
        let mut launch = child::launch(app, exe, Role::Front, self.root);
        launch.player(self.player.map(|m| m.name.as_str()));
        if let Some(r) = reason {
            launch.env(neochumby::session::REASON_ENV, r.as_str());
        }
        // ncinit stops drawing on the screen: it's about to be the app's.
        let _ = std::fs::write("/tmp/neochumby.started", "");
        eprintln!(
            "neochumby: opening {}{}",
            app.name,
            reason.map(|r| format!(" ({})", r.as_str())).unwrap_or_default()
        );
        if app.button
            && let Some(fd) = self.device.button_fd()
        {
            launch.env(neochumby::input::BUTTON_ENV, fd.to_string()).keep(fd);
        }
        if let Some(dir) = self.services.storage.dir(app, jail::owner(app)) {
            launch.storage(dir);
        }
        let mut terminal = None;
        if app.text()
            && let Some((t, slave)) = self.device.terminal(app)?
        {
            launch.terminal(slave).env("TERM", neochumby::term::TERM);
            terminal = Some(t);
        }
        let (child, pipe) = match launch.spawn() {
            Ok(started) => started,
            Err(e) => {
                // Its terminal closed with the Launch: the helper goes.
                if let Some(t) = terminal {
                    t.finish();
                }
                return Err(e);
            }
        };
        self.services.front(&app.name);
        Ok(Front { app, child, pipe, asked: None, unknown: 0, terminal })
    }

    /// Watches the app in front until it has gone; what to do next.
    fn watch(&mut self, mut f: Front<'a>) -> Next<'a> {
        loop {
            neochumby::sleep_ms(self.timing.tick_ms);
            if let Some(t) = self.transitions.as_mut() {
                t.keep_screen();
            }
            if self.device.escaped() {
                eprintln!("neochumby: escape: ending {} and what it started", f.app.name);
                let _ = child::end(&mut f.child, self.timing.patience);
                self.suppressed = true;
                return Next::Open(start::home(self.apps).unwrap_or(self.start), None);
            }
            if self.device.restart() {
                eprintln!("neochumby: restart: ending {} and what it started", f.app.name);
                let _ = child::end(&mut f.child, self.timing.patience);
                return Next::Restart;
            }
            if f.app.button {
                self.button.forget();
            } else if let Some(down) = self.device.button()
                && self.button.press(down)
            {
                // A person chose this.
                self.suppressed = false;
                if f.app.name == self.start.name && f.pipe.try_send(&Notice::Button.line()) {
                    eprintln!("neochumby: the top button: told {}", f.app.name);
                } else {
                    eprintln!("neochumby: the top button: ending {}, opening {}", f.app.name, self.start.name);
                    let _ = child::end(&mut f.child, self.timing.patience);
                    return Next::Open(self.start, Some(Reason::Button));
                }
            }
            // The rest of a line the pipe had no room for.
            f.pipe.flush();
            self.read(&mut f);
            let ev = self.services.poll(&f.app.name);
            if !ev.died.is_empty() {
                if ev.died.iter().any(|(app, _)| self.speaker_by == Some((app.name.as_str(), Role::Service))) {
                    self.speaker_by = None;
                }
                if ev.died.iter().any(|(app, _)| self.playing_by == Some((app.name.as_str(), Role::Service))) {
                    self.stop_playing("its service has gone");
                }
                // The dead service, or something it started, may have held
                // the speaker; a live player that holds it is left alone.
                match self.device.speaker_holder() {
                    Some(pid) => eprintln!("neochumby: process {pid} holds the speaker; leaving it as it is"),
                    None => self.device.reset_speaker(Duration::ZERO),
                }
            }
            for (from, req) in ev.requests {
                let req = match req {
                    Request::Speaker(on) => {
                        self.speaker(from, Role::Service, on);
                        continue;
                    }
                    Request::Play(url) => {
                        self.play(from, Role::Service, url);
                        continue;
                    }
                    Request::Brightness(level) => {
                        self.brightness(&format!("service {}", from.name), from, level);
                        continue;
                    }
                    Request::Player(what) => {
                        self.player(&format!("service {}", from.name), from, what);
                        continue;
                    }
                    other => other,
                };
                if f.asked.is_some() {
                    eprintln!(
                        "neochumby: service {} asks: {}; dropped: {} has asked already",
                        from.name,
                        req.line().trim_end(),
                        f.app.name
                    );
                    continue;
                }
                if let Some(next) = self.interrupting(&f, from, req) {
                    eprintln!("neochumby: service {} replaces {}", from.name, f.app.name);
                    let _ = child::end(&mut f.child, self.timing.patience);
                    return next;
                }
            }
            self.handover(&f);
            if self.services.storage.due() {
                self.services.storage.keep_if_due();
                self.services.end_over_storage();
                if let Some(used) = self.services.storage.over(f.app) {
                    eprintln!("neochumby: {}: its storage holds {used} bytes, over its limit; ending it", f.app.name);
                    let status = child::end(&mut f.child, Duration::ZERO);
                    return self.ended(f, status);
                }
            }
            if let Some(owners) = self.network.due() {
                self.services.end_offline(&owners);
                if jail::offline(f.app).is_some_and(|n| owners.contains(&n)) {
                    eprintln!(
                        "neochumby: {} has an internet socket open, without network access; ending it",
                        f.app.name
                    );
                    let status = child::end(&mut f.child, Duration::ZERO);
                    return self.ended(f, status);
                }
            }
            // Exited, but not reaped yet (process::exited), so its group
            // can still be ended safely: child::end does, and reaps it.
            let status = match exited(f.child.id()) {
                Ok(false) => match f.asked {
                    Some((_, at)) if at.elapsed() >= self.timing.grace => {
                        eprintln!("neochumby: {} asked, but hasn't exited; ending it", f.app.name);
                        child::end(&mut f.child, self.timing.patience)
                    }
                    _ => continue,
                },
                // Anything it started goes with it.
                Ok(true) | Err(_) => child::end(&mut f.child, self.timing.patience),
            };
            // What it wrote just before it exited.
            self.read(&mut f);
            return self.ended(f, status);
        }
    }

    /// `speaker <volume>` or `speaker off` from `app`, as `role`: only for
    /// an app whose access lists the speaker.
    fn speaker(&mut self, app: &'a App, role: Role, on: Option<u32>) {
        if !app.access.has(Word::Speaker) {
            eprintln!("neochumby: {}: asks for the speaker, but its access doesn't list it", app.name);
            return;
        }
        match on {
            Some(v) => eprintln!("neochumby: {} asks for the speaker, at {v}", app.name),
            None => eprintln!("neochumby: {} gives the speaker back", app.name),
        }
        match on {
            Some(v) => {
                self.device.unmute(v);
                self.speaker_by = Some((app.name.as_str(), role));
            }
            None if self.speaker_by == Some((app.name.as_str(), role)) => {
                self.speaker_by = None;
                self.device.reset_speaker(Duration::ZERO);
            }
            // A player that yielded, after the next one took the speaker.
            None => {}
        }
    }

    /// `play <url>` or `play off` from `app`, as `role`: only for an app
    /// whose access lists the speaker. A new stream replaces any other
    /// (the player plays one); `play off` stops only the app's own.
    fn play(&mut self, app: &'a App, role: Role, url: Option<StreamUrl>) {
        if !app.access.has(Word::Speaker) {
            eprintln!("neochumby: {}: asks to play, but its access doesn't list the speaker", app.name);
            return;
        }
        match url {
            Some(u) => {
                eprintln!("neochumby: {} asks to play {u}", app.name);
                self.device.play(Some(u.as_str()));
                self.playing_by = Some((app.name.as_str(), role));
            }
            None if self.playing_by.is_some_and(|(n, _)| app.name == n) => self.stop_playing("it asked"),
            // Another app's stream, or none.
            None => {}
        }
    }

    /// Stops the stream the session plays, if it plays one; `why`, for the
    /// log.
    fn stop_playing(&mut self, why: &str) {
        if let Some((name, _)) = self.playing_by.take() {
            eprintln!("neochumby: stopping {name}'s stream: {why}");
            self.device.play(None);
        }
    }

    /// The speaker's handover, for the stream the session plays: when a
    /// process outside the group of the app that asked holds the speaker,
    /// a newer player has taken it, and the stream stops. (One that asks
    /// to play without holding the speaker plays muted, and is left to.)
    fn handover(&mut self, f: &Front<'a>) {
        let Some((name, role)) = self.playing_by else { return };
        let Some(holder) = self.device.speaker_group() else { return };
        let ours = match role {
            Role::Front => Some(f.child.id()),
            Role::Service => self.services.pid(name),
            // It has no line to the session, so never asks to play.
            Role::Transition => None,
        };
        if ours != Some(holder) {
            self.stop_playing(&format!("process group {holder} has taken the speaker"));
        }
    }

    /// `brightness <level>` from `app` (its exec or its service; `who`
    /// says which, for the log): only from the start app.
    fn brightness(&mut self, who: &str, app: &App, level: u32) {
        if app.name != self.start.name {
            eprintln!("neochumby: {who} asks for brightness {level}; refused: only the start app and its service may");
            return;
        }
        eprintln!("neochumby: {who} sets the brightness to {level}");
        self.device.brightness(Some(level));
        self.lit = true;
    }

    /// Takes in what the app in front has asked for.
    fn read(&mut self, f: &mut Front<'a>) {
        for line in f.pipe.receive().lines {
            let next = match Request::parse(&line) {
                Some(Request::Speaker(on)) => {
                    self.speaker(f.app, Role::Front, on);
                    continue;
                }
                Some(Request::Play(url)) => {
                    self.play(f.app, Role::Front, url);
                    continue;
                }
                Some(Request::Brightness(level)) => {
                    self.brightness(&f.app.name, f.app, level);
                    continue;
                }
                Some(Request::Player(what)) => {
                    self.player(&f.app.name, f.app, what);
                    continue;
                }
                Some(Request::Open(name)) => match self.openable(&name) {
                    Ok(app) => {
                        // Opened by hand.
                        self.suppressed = false;
                        Next::Open(app, None)
                    }
                    Err(why) => {
                        eprintln!("neochumby: {} asks to open {name}: {why}", f.app.name);
                        continue;
                    }
                },
                None => {
                    f.unknown += 1;
                    if f.unknown <= LOGGED_UNKNOWN {
                        eprintln!("neochumby: {}: ignoring {line:?}", f.app.name);
                    }
                    if f.unknown == LOGGED_UNKNOWN {
                        eprintln!("neochumby: {}: not logging more lines it doesn't know", f.app.name);
                    }
                    continue;
                }
            };
            eprintln!("neochumby: {} asks: {line}", f.app.name);
            let at = f.asked.map_or_else(Instant::now, |(_, at)| at);
            f.asked = Some((next, at));
        }
    }

    /// What a service's request makes the session do next, ending the app in
    /// front, if it may.
    fn interrupting(&self, f: &Front<'a>, from: &App, req: Request) -> Option<Next<'a>> {
        let next = match &req {
            // Taken in before it gets here (watch).
            Request::Speaker(_) | Request::Play(_) | Request::Brightness(_) | Request::Player(_) => return None,
            Request::Open(name) => match self.openable(name) {
                // What's in front already (its frontend, perhaps).
                Ok(app) if app.name == f.app.name => return None,
                Ok(app) => Next::Open(app, None),
                Err(why) => {
                    eprintln!("neochumby: service {} asks to open {name}: {why}", from.name);
                    return None;
                }
            },
        };
        match may_interrupt(&from.name, &self.start.name, f.app, self.suppressed) {
            Ok(()) => Some(next),
            Err(why) => {
                eprintln!("neochumby: service {} asks: {}; refused: {why}", from.name, req.line().trim_end());
                None
            }
        }
    }

    /// `player <what>` from `app` (its exec or its service; `who` says
    /// which, for the log): passed on to the default player's service as
    /// `pause` or `resume`, if `app` is the start app.
    fn player(&mut self, who: &str, app: &App, what: Player) {
        let asked = Request::Player(what).line();
        let asked = asked.trim_end();
        if app.name != self.start.name {
            eprintln!("neochumby: {who} asks: {asked}; refused: only the start app and its service may");
            return;
        }
        let Some(player) = self.player else {
            eprintln!("neochumby: {who} asks: {asked}; there's no player here");
            return;
        };
        let resume = match what {
            Player::Pause => false,
            Player::Resume => true,
            Player::Toggle => !self.playing,
        };
        let notice = if resume { Notice::Resume } else { Notice::Pause };
        match self.services.tell(&player.name, &notice) {
            Ok(()) => {
                eprintln!("neochumby: {who} asks: {asked}; told {}: {}", player.name, notice.line().trim_end());
                self.playing = resume;
            }
            Err(why) => eprintln!("neochumby: {who} asks: {asked}; {} can't be told: {why}", player.name),
        }
    }

    /// An app that can be opened: in the tree, with an `exec`, and runnable.
    /// For an app with an approved frontend, that frontend (frontend.rs).
    fn openable(&self, name: &str) -> Result<&'a App, &'static str> {
        let name = frontend::instead_of(name).unwrap_or(name);
        let app = self.apps.iter().find(|a| a.name == name).ok_or("no such app here")?;
        if app.exec.is_none() {
            Err("it has nothing to open (no exec)")
        } else if !app.runnable() {
            Err("it needs a paired neochumbyd")
        } else {
            Ok(app)
        }
    }

    /// What to do once the app in front has exited.
    fn ended(&mut self, f: Front<'a>, status: std::io::Result<ExitStatus>) -> Next<'a> {
        if let Some((next, _)) = f.asked {
            return next;
        }
        eprintln!("neochumby: {} ended: {status:?}", f.app.name);
        if f.app.name == self.start.name {
            return self.failed(f.app);
        }
        Next::Open(self.start, None)
    }

    /// `app` failed to start, or exited without asking for anything. When
    /// that's the start app, it counts towards falling back.
    fn failed(&mut self, app: &'a App) -> Next<'a> {
        if app.name != self.start.name {
            return Next::Open(self.start, None);
        }
        self.failures.retain(|t| t.elapsed() < FAILURE_WINDOW);
        self.failures.push(Instant::now());
        if self.failures.len() >= FAILURES {
            match start::home(self.apps) {
                Some(home) if home.name != self.start.name => {
                    eprintln!("neochumby: {} keeps failing; {} is the start app instead", self.start.name, home.name);
                    self.start = home;
                    self.failures.clear();
                }
                _ => {
                    eprintln!("neochumby: {} keeps failing", self.start.name);
                    return Next::GiveUp;
                }
            }
        }
        neochumby::sleep_ms(self.timing.retry.as_millis() as u32);
        Next::Open(self.start, None)
    }
}

#[cfg(test)]
mod tests {
    //! The session driven for real, with shell scripts as apps and
    //! services. Each writes a line to `log` in the tree as it starts, and
    //! its requests to the pipe as an app would.

    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use neochumby::apps;

    use super::*;

    /// One test at a time: a script being written while another test forks
    /// can fail to run ("text file busy").
    static ONE: Mutex<()> = Mutex::new(());

    #[derive(Clone, Default)]
    struct Fake {
        escape: Arc<AtomicBool>,
        resets: Arc<AtomicUsize>,
        /// The volumes the speaker was unmuted at, in order.
        unmuted: Arc<Mutex<Vec<u32>>>,
        /// The button's level, and a file standing in for it.
        down: Arc<AtomicBool>,
        switch: Option<Arc<std::fs::File>>,
        closed: Arc<AtomicBool>,
        /// A pid file, whose process must be gone when the button closes.
        gone_at_close: Option<PathBuf>,
        /// Who the speaker's holder is said to be.
        holder: Option<u32>,
        restart: Arc<AtomicBool>,
        /// The tree, where a script's `end` leaves a file: a restart.
        root: Option<PathBuf>,
        /// The backlight levels set, in order (None: the boot's).
        lit: Arc<Mutex<Vec<Option<u32>>>>,
        /// The streams played, in order (None: stopped).
        played: Arc<Mutex<Vec<Option<String>>>>,
        /// The process group said to hold the speaker; 0 for none.
        speaker_group: Arc<AtomicU32>,
        /// Where the apps' directories are.
        storage: Option<PathBuf>,
    }

    impl Device for Fake {
        fn escaped(&mut self) -> bool {
            self.escape.swap(false, Ordering::SeqCst)
        }

        fn reset_speaker(&mut self, _wait: Duration) {
            self.resets.fetch_add(1, Ordering::SeqCst);
        }

        fn unmute(&mut self, volume: u32) {
            self.unmuted.lock().unwrap().push(volume);
        }

        fn speaker_holder(&self) -> Option<u32> {
            self.holder
        }

        fn restart(&mut self) -> bool {
            self.restart.swap(false, Ordering::SeqCst)
                || self.root.as_ref().is_some_and(|r| std::fs::remove_file(r.join("end")).is_ok())
        }

        fn brightness(&mut self, level: Option<u32>) {
            self.lit.lock().unwrap().push(level);
        }

        fn play(&mut self, url: Option<&str>) {
            self.played.lock().unwrap().push(url.map(str::to_string));
        }

        fn speaker_group(&self) -> Option<u32> {
            Some(self.speaker_group.load(Ordering::SeqCst)).filter(|g| *g != 0)
        }

        fn storage_keep(&self) -> Option<PathBuf> {
            None
        }

        fn storage_base(&self) -> PathBuf {
            self.storage.clone().unwrap_or_else(|| std::env::temp_dir().join("neochumby-no-storage"))
        }

        fn button(&mut self) -> Option<bool> {
            self.switch.as_ref().map(|_| self.down.load(Ordering::SeqCst))
        }

        fn button_fd(&self) -> Option<RawFd> {
            use std::os::fd::AsRawFd;
            self.switch.as_ref().map(|f| f.as_raw_fd())
        }

        fn close_button(&mut self) {
            self.switch = None;
            if let Some(pid) = &self.gone_at_close {
                let pid = std::fs::read_to_string(pid).unwrap();
                let alive = std::process::Command::new("kill").args(["-0", pid.trim()]).status().unwrap().success();
                assert!(!alive, "a process the button app started is still running as the button closes");
            }
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    /// A Fake with a button: /dev/null, close-on-exec, standing in for it.
    fn with_button() -> Fake {
        let f = std::fs::File::open("/dev/null").unwrap();
        neochumby_sys::fd::set_cloexec(std::os::fd::AsFd::as_fd(&f), true).unwrap();
        Fake { switch: Some(Arc::new(f)), ..Fake::default() }
    }

    /// Waits for a line starting with `start` in the log.
    fn wait_for(root: &Path, start: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !log(root).iter().any(|l| l.starts_with(start)) {
            assert!(Instant::now() < deadline, "no {start:?} in the log");
            neochumby::sleep_ms(10);
        }
    }

    /// Presses the button for 200 ms.
    fn press(down: &AtomicBool) {
        down.store(true, Ordering::SeqCst);
        neochumby::sleep_ms(200);
        down.store(false, Ordering::SeqCst);
    }

    fn timing() -> Timing {
        Timing {
            tick_ms: 10,
            grace: Duration::from_millis(300),
            patience: Duration::from_secs(1),
            retry: Duration::from_millis(10),
            service_backoff: Backoff::new(Duration::from_millis(50), Duration::from_millis(200)),
            service_patience: Duration::from_secs(1),
            min_gap: Duration::from_millis(20),
        }
    }

    /// Writes an executable script that logs `{tag} $NEOCHUMBY_REASON` as it
    /// starts, then runs `body` with $runs (how many times `tag` has
    /// started, this one included), `ask` (writes a line to the pipe) and
    /// `end` (ends the session, as a restart does, and waits for that).
    /// In bash: dash's `>&N` takes one digit, and with other tests' files open
    /// the pipe's descriptor can be 10 or more.
    fn script(path: &Path, tag: &str, body: &str) {
        let script = format!(
            "#!/usr/bin/env bash\nlog=\"$NEOCHUMBY_ROOT/log\"\necho \"{tag} $NEOCHUMBY_REASON\" >> \"$log\"\n\
             runs=$(grep -c '^{tag} ' \"$log\")\nask() {{ echo \"$1\" >&\"$NEOCHUMBY_SESSION\"; }}\n\
             end() {{ touch \"$NEOCHUMBY_ROOT/end\"; exec sleep 30; }}\n{body}\n"
        );
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A tree of apps: (name, manifest lines after exec, script body).
    fn tree(test: &str, apps: &[(&str, &str, &str)]) -> PathBuf {
        tree_with(test, apps, &[])
    }

    /// A tree of apps, and services: (app, script body), logged as
    /// `<app>-svc`.
    fn tree_with(test: &str, apps: &[(&str, &str, &str)], services: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("neochumby-session-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (name, manifest, body) in apps {
            let dir = root.join("apps").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let mut manifest = format!("exec={name}\n{manifest}");
            if let Some((_, body)) = services.iter().find(|(app, _)| app == name) {
                manifest += "service=svc\n";
                script(&dir.join("svc"), &format!("{name}-svc"), body);
            }
            std::fs::write(dir.join("manifest"), manifest).unwrap();
            script(&dir.join(name), name, body);
        }
        std::fs::write(root.join("log"), "").unwrap();
        root
    }

    fn log(root: &Path) -> Vec<String> {
        std::fs::read_to_string(root.join("log")).unwrap().lines().map(|l| l.trim_end().to_string()).collect()
    }

    /// The log's lines from apps, leaving out the services'.
    fn apps_log(root: &Path) -> Vec<String> {
        log(root).into_iter().filter(|l| !l.contains("-svc") && !l.starts_with("svc-heard")).collect()
    }

    fn run(root: &Path, choices: &[(&str, &str)], escape: Arc<AtomicBool>) {
        run_on(root, choices, Fake { escape, ..Fake::default() });
    }

    fn run_on(root: &Path, choices: &[(&str, &str)], fake: Fake) {
        run_timed(root, choices, fake, timing());
    }

    fn run_timed(root: &Path, choices: &[(&str, &str)], fake: Fake, timing: Timing) -> Ended {
        let all = apps::all(root);
        let start = start::choose(&all, choices.first().copied()).expect("a start app");
        let player = crate::player::choose(&all, None);
        Session::new(&all, &[], root, start, player, Fake { root: Some(root.to_path_buf()), ..fake }, timing).run()
    }

    /// Waits for the process whose pid is in `pid_file` to be gone.
    fn gone(pid_file: &Path) {
        let pid = std::fs::read_to_string(pid_file).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let running = || std::process::Command::new("kill").args(["-0", pid.trim()]).status().unwrap().success();
        while running() {
            assert!(Instant::now() < deadline, "{} still running", pid_file.display());
            neochumby::sleep_ms(20);
        }
    }

    /// A service's loop: for each notice, logs it, then runs `cases` (a
    /// shell `case` body on $line).
    fn listen(cases: &str) -> String {
        format!(
            "while read -r line <&\"$NEOCHUMBY_SESSION\"; do\n  echo \"svc-heard $line\" >> \"$log\"\n  \
             case \"$line\" in\n{cases}\n  esac\ndone"
        )
    }

    #[test]
    fn what_an_app_started_goes_when_it_exits() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let pid = "\"$NEOCHUMBY_ROOT/pid\"";
        let root = tree(
            "group",
            &[
                ("home", "start=true\n", "[ $runs = 1 ] || { end; exit 0; }\nask 'open game'"),
                // A helper left behind as it exits.
                ("game", "", &format!("sleep 30 &\necho $! > {pid}.new\nmv {pid}.new {pid}")),
            ],
        );
        run(&root, &[], Arc::default());
        assert_eq!(log(&root), ["home", "game", "home"]);
        gone(&root.join("pid"));
    }

    #[test]
    fn apps_opening_each_other_cant_spin() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let stop = "\"$NEOCHUMBY_ROOT/stop\"";
        let root = tree(
            "spin",
            &[
                ("home", "start=true\n", &format!("[ -f {stop} ] && {{ end; exit 0; }}\nask 'open game'")),
                ("game", "", "exit 0"),
            ],
        );
        let stop_file = root.join("stop");
        std::thread::spawn(move || {
            neochumby::sleep_ms(1000);
            std::fs::write(stop_file, "").unwrap();
        });
        run_timed(&root, &[], Fake::default(), Timing { min_gap: Duration::from_millis(200), ..timing() });
        // About one open every 200 ms for a second.
        let games = log(&root).iter().filter(|l| *l == "game").count();
        assert!((1..=4).contains(&games), "{games} games");
    }

    /// `play` from an app with the speaker, and only one: its stream stops
    /// when it says so, and when it goes.
    #[test]
    fn play_is_for_apps_with_the_speaker_and_stops_with_them() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree(
            "play",
            &[
                ("home", "start=true\n", "case $runs in 1) ask 'open quiet' ;; 2) ask 'open radio' ;; *) end ;; esac"),
                // Not allowed, and not a URL play takes: nothing happens.
                ("quiet", "", "ask 'play http://h/quiet'; ask 'play https://h/s'; sleep 0.2"),
                (
                    "radio",
                    "access=speaker\n",
                    "ask 'play http://h/a'; sleep 0.2; ask 'play off'; ask 'play http://h/b'; sleep 0.2",
                ),
            ],
        );
        let fake = Fake::default();
        let played = fake.played.clone();
        run_on(&root, &[], fake);
        assert_eq!(log(&root), ["home", "quiet", "home", "radio", "home"]);
        let p = |s: &str| Some(s.to_string());
        // b stops as radio goes, without asking.
        assert_eq!(*played.lock().unwrap(), [p("http://h/a"), None, p("http://h/b"), None]);
    }

    /// A service's stream stops when another process takes the speaker
    /// (the handover), and at the end.
    #[test]
    fn a_services_stream_stops_for_a_newer_player_and_at_the_end() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let stop = "\"$NEOCHUMBY_ROOT/stop\"";
        let root = tree_with(
            "handover",
            &[
                ("home", "start=true\n", &format!("until [ -f {stop} ]; do sleep 0.02; done\nend")),
                ("radio", "access=speaker\n", "exit 0"),
            ],
            &[(
                "radio",
                "echo $$ > \"$NEOCHUMBY_ROOT/svc-pid\"\nask 'play http://h/one'\necho 'radio asked' >> \"$log\"\n\
                 until [ -f \"$NEOCHUMBY_ROOT/again\" ]; do sleep 0.02; done\n\
                 ask 'play http://h/two'\necho 'radio asked again' >> \"$log\"\nexec sleep 30",
            )],
        );
        let fake = Fake::default();
        let (played, group) = (fake.played.clone(), fake.speaker_group.clone());
        let r = root.clone();
        std::thread::spawn(move || {
            wait_for(&r, "radio asked");
            // Its own group holds the speaker: it plays on.
            let pid = std::fs::read_to_string(r.join("svc-pid")).unwrap().trim().parse().unwrap();
            group.store(pid, Ordering::SeqCst);
            neochumby::sleep_ms(200);
            // Another player takes it.
            group.store(4242, Ordering::SeqCst);
            neochumby::sleep_ms(200);
            group.store(0, Ordering::SeqCst);
            // Free again: it plays again, and the session ends.
            std::fs::write(r.join("again"), "").unwrap();
            wait_for(&r, "radio asked again");
            neochumby::sleep_ms(200);
            std::fs::write(r.join("stop"), "").unwrap();
        });
        run_on(&root, &[("settings", "home")], fake);
        let p = |s: &str| Some(s.to_string());
        assert_eq!(*played.lock().unwrap(), [p("http://h/one"), None, p("http://h/two"), None]);
    }

    /// `brightness` from the start app and its service; not from another
    /// app. The boot's level comes back at the end.
    #[test]
    fn brightness_is_the_start_apps() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree_with(
            "brightness",
            &[
                (
                    "home",
                    "start=true\n",
                    "if [ $runs = 1 ]; then ask 'brightness 9000'; ask 'open other'; exit 0; fi\n\
                     until grep -q '^home lit' \"$log\"; do sleep 0.02; done\nsleep 0.2\nend",
                ),
                ("other", "", "ask 'brightness 1'; sleep 0.2"),
            ],
            &[(
                "home",
                "while read -r line <&\"$NEOCHUMBY_SESSION\"; do\n  \
                   [ \"$line\" = 'front other' ] || continue\n  \
                   until grep -q '^other' \"$log\"; do sleep 0.02; done\n  \
                   sleep 0.1; ask 'brightness 65535'; echo 'home lit' >> \"$log\"\n\
                 done",
            )],
        );
        let fake = Fake::default();
        let lit = fake.lit.clone();
        run_on(&root, &[("settings", "home")], fake);
        assert_eq!(*lit.lock().unwrap(), [Some(9000), Some(65535), None]);
    }

    /// `storage`: a directory of the app's own, named by
    /// NEOCHUMBY_STORAGE, for its exec and service alike. A service that
    /// grows it past its limit is ended, and started again as usual.
    #[test]
    fn storage_is_the_apps_own_and_limited() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree_with(
            "storage",
            &[
                (
                    "home",
                    "start=true\n",
                    "echo \"home-env [$NEOCHUMBY_NAME] [$NEOCHUMBY_STORAGE]\" >> \"$log\"\n\
                     until grep -q '^keeper tidied' \"$log\"; do sleep 0.05; done\nend",
                ),
                ("keeper", "access=storage\n", "exit 0"),
            ],
            &[(
                "keeper",
                "echo \"keeper-env [$NEOCHUMBY_STORAGE]\" >> \"$log\"\n\
                 if [ $runs = 1 ]; then\n  \
                   echo 3 > \"$NEOCHUMBY_STORAGE/station\"\n  \
                   dd if=/dev/zero of=\"$NEOCHUMBY_STORAGE/big\" bs=1024 count=70 2>/dev/null\n  \
                   exec sleep 30\n\
                 fi\n\
                 rm \"$NEOCHUMBY_STORAGE/big\"; echo 'keeper tidied' >> \"$log\"; exec sleep 30",
            )],
        );
        let base = root.join("psp-apps");
        let fake = Fake { storage: Some(base.clone()), ..Fake::default() };
        let t = Instant::now();
        run_on(&root, &[("settings", "home")], fake);
        let log = log(&root);
        let mine = format!("keeper-env [{}]", base.join("keeper").display());
        assert_eq!(log.iter().filter(|l| **l == mine).count(), 2, "{log:?}");
        // home has no storage, but a name.
        assert!(
            log.iter().any(|l| l.starts_with("home-env [") && l.ends_with("] []") && l != "home-env [] []"),
            "{log:?}"
        );
        assert_eq!(std::fs::read_to_string(base.join("keeper").join("station")).unwrap(), "3\n");
        assert!(t.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn the_speaker_is_set_for_apps_whose_access_lists_it() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree(
            "speaker",
            &[
                ("home", "start=true\n", "[ $runs = 1 ] || { end; exit 0; }\nask 'open quiet'"),
                // Not allowed: nothing happens.
                ("quiet", "", "ask 'speaker 90'; sleep 0.3; ask 'open loud'"),
                // Unmuted at one volume, then another; its going, without
                // `speaker off`, puts the speaker back.
                ("loud", "access=screen,speaker\n", "ask 'speaker 40'; sleep 0.3; ask 'speaker 70'; sleep 0.3"),
            ],
        );
        let fake = Fake::default();
        let (unmuted, resets) = (fake.unmuted.clone(), fake.resets.clone());
        run_on(&root, &[("settings", "home")], fake);
        assert_eq!(log(&root), ["home", "quiet", "loud", "home"]);
        assert_eq!(*unmuted.lock().unwrap(), [40, 70]);
        // Once as loud went, and once as the session ended.
        assert_eq!(resets.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn apps_open_apps_and_the_start_app_comes_back() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree(
            "open",
            &[
                (
                    "home",
                    "start=true\n",
                    "[ $runs = 1 ] || { end; exit 0; }\nprintf 'hello\\nopen nosuch\\nopen Bad\\n' >&\"$NEOCHUMBY_SESSION\"\nask 'open game'",
                ),
                // Exits without asking: back to the start app.
                ("game", "title=GAME\n", "exit 3"),
                // Can't be the start app: no start=true.
                ("wx", "", "end"),
            ],
        );
        run(&root, &[("settings", "wx")], Arc::default());
        assert_eq!(log(&root), ["home", "game", "home"]);
    }

    #[test]
    fn a_failing_start_app_falls_back_to_home() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree("fail", &[("home", "start=true\n", "end"), ("wx", "start=true\n", "exit 1")]);
        run(&root, &[("settings", "wx")], Arc::default());
        assert_eq!(log(&root), ["wx", "wx", "wx", "wx", "wx", "home"]);
    }

    #[test]
    fn home_failing_ends_the_session() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree("homefail", &[("home", "start=true\n", "exit 0")]);
        assert_eq!(run_timed(&root, &[], Fake::default(), timing()), Ended::GaveUp);
        assert_eq!(log(&root).len(), FAILURES);
    }

    #[test]
    fn an_app_that_asks_and_stays_is_ended() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree(
            "grace",
            &[
                ("home", "start=true\n", "[ $runs = 1 ] || { end; exit 0; }\nask 'open game'\nexec sleep 30"),
                ("game", "", "exit 0"),
            ],
        );
        let t = Instant::now();
        run(&root, &[], Arc::default());
        assert_eq!(log(&root), ["home", "game", "home"]);
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn the_escape_hatch_ends_the_front_app_and_opens_home() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree(
            "escape",
            &[
                ("home", "start=true\n", "end"),
                // It and what it started: both should go.
                ("wx", "start=true\n", "sleep 30 &\necho $! > \"$NEOCHUMBY_ROOT/pid\"\nwait"),
            ],
        );
        let escape = Arc::new(AtomicBool::new(false));
        let flag = escape.clone();
        let pid_file = root.join("pid");
        std::thread::spawn(move || {
            while !pid_file.exists() {
                neochumby::sleep_ms(10);
            }
            flag.store(true, Ordering::SeqCst);
        });
        run(&root, &[("conf", "wx")], escape);
        assert_eq!(log(&root), ["wx", "home"]);
        gone(&root.join("pid"));
    }

    /// Presses the button once `start` is in the log, from a thread.
    fn press_after(fake: &Fake, root: &Path, start: &'static str) {
        let (down, r) = (fake.down.clone(), root.to_path_buf());
        std::thread::spawn(move || {
            wait_for(&r, start);
            neochumby::sleep_ms(100);
            press(&down);
        });
    }

    #[test]
    fn a_press_tells_the_start_app_in_front() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree(
            "buttonline",
            &[(
                "wx",
                "start=true\n",
                "while read -r line <&\"$NEOCHUMBY_SESSION\"; do\n  echo \"wx heard $line\" >> \"$log\"\n  \
                 [ \"$line\" = button ] && { end; exit 0; }\ndone",
            )],
        );
        let fake = with_button();
        press_after(&fake, &root, "wx");
        run_on(&root, &[("settings", "wx")], fake);
        // Told, not opened again.
        assert_eq!(log(&root), ["wx", "wx heard button"]);
    }

    #[test]
    fn a_start_app_that_ignores_the_line_stays() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree("buttonignored", &[("wx", "start=true\n", "sleep 1\nend")]);
        let fake = with_button();
        press_after(&fake, &root, "wx");
        run_on(&root, &[("settings", "wx")], fake);
        assert_eq!(log(&root), ["wx"]);
    }

    #[test]
    fn a_start_app_that_cant_be_told_is_opened_again() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree(
            "buttonclosed",
            &[(
                "wx",
                "start=true\n",
                // Closes its pipe, so the line can't be written.
                "[ $runs = 1 ] || { end; exit 0; }\neval \"exec $NEOCHUMBY_SESSION>&-\"\nexec sleep 30",
            )],
        );
        let fake = with_button();
        press_after(&fake, &root, "wx");
        run_on(&root, &[("settings", "wx")], fake);
        assert_eq!(log(&root), ["wx", "wx button"]);
    }

    #[test]
    fn nothing_a_button_app_started_outlives_the_button() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let pid = "\"$NEOCHUMBY_ROOT/pid\"";
        let root = tree(
            "buttonhelper",
            &[
                ("wx", "start=true\n", "ask 'open game'"),
                // A helper, holding a copy of the button, and the end.
                ("game", "button=true\n", &format!("sleep 30 &\necho $! > {pid}.new\nmv {pid}.new {pid}\nend")),
            ],
        );
        let fake = Fake { gone_at_close: Some(root.join("pid")), ..with_button() };
        let closed = fake.closed.clone();
        run_on(&root, &[("settings", "wx")], fake);
        assert_eq!(log(&root), ["wx", "game"]);
        assert!(closed.load(Ordering::SeqCst));
    }

    #[test]
    fn a_press_returns_to_the_start_app() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree(
            "button",
            &[
                ("wx", "start=true\n", "[ $runs = 1 ] || { end; exit 0; }\nask 'open game'"),
                ("game", "", "exec sleep 30"),
            ],
        );
        let fake = with_button();
        // Held as the session starts: not a press.
        fake.down.store(true, Ordering::SeqCst);
        let (down, closed, r) = (fake.down.clone(), fake.closed.clone(), root.clone());
        std::thread::spawn(move || {
            neochumby::sleep_ms(100);
            down.store(false, Ordering::SeqCst);
            wait_for(&r, "game");
            // Up for a few of the session's ticks first, so that it sees the
            // release whenever the game opened.
            neochumby::sleep_ms(100);
            press(&down);
        });
        run_on(&root, &[("settings", "wx")], fake);
        assert_eq!(log(&root), ["wx", "game", "wx button"]);
        assert!(closed.load(Ordering::SeqCst), "the button wasn't closed at the end");
    }

    #[test]
    fn an_app_with_button_true_gets_the_button() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let fake = with_button();
        let fd = fake.button_fd().unwrap();
        // Logs whether it was handed the button, and whether the file is
        // open in it.
        let check = format!(
            "if [ -e /dev/fd/{fd} ]; then o=open; else o=closed; fi\n\
             echo \"$(basename $0) button=$NEOCHUMBY_BUTTON $o\" >> \"$log\""
        );
        let root = tree(
            "handover",
            &[
                ("wx", "start=true\n", &format!("{check}\n[ $runs = 1 ] || {{ end; exit 0; }}\nask 'open game'")),
                ("game", "button=true\n", &format!("{check}\nsleep 1\necho 'game done' >> \"$log\"")),
            ],
        );
        let (down, r) = (fake.down.clone(), root.clone());
        std::thread::spawn(move || {
            wait_for(&r, "game");
            press(&down);
        });
        run_on(&root, &[("settings", "wx")], fake);
        assert_eq!(
            log(&root),
            [
                "wx".to_string(),
                "wx button= closed".into(),
                "game".into(),
                format!("game button={fd} open"),
                "game done".into(),
                "wx".into(),
                "wx button= closed".into(),
            ]
        );
    }

    #[test]
    fn rules_for_services() {
        let mut game = start::tests::app("doom", false);
        let wx = start::tests::app("wx", true);
        // Over the start app: any service. Over another: the start app's.
        assert_eq!(may_interrupt("wx", "wx", &wx, false), Ok(()));
        assert_eq!(may_interrupt("alarm", "wx", &wx, false), Ok(()));
        assert_eq!(may_interrupt("wx", "wx", &game, false), Ok(()));
        assert!(may_interrupt("alarm", "wx", &game, false).is_err());
        // Not after the escape hatch, nor over interrupt = false.
        assert!(may_interrupt("wx", "wx", &game, true).is_err());
        assert!(may_interrupt("alarm", "wx", &wx, true).is_err());
        game.interrupt = false;
        assert!(may_interrupt("wx", "wx", &game, false).is_err());
    }

    #[test]
    fn the_start_apps_service_opens_apps_over_others() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree_with(
            "service",
            &[
                ("wx", "start=true\n", "[ $runs = 1 ] || { end; exit 0; }\nexec sleep 30"),
                ("game", "", "exec sleep 30"),
            ],
            &[(
                "wx",
                &listen(
                    "    'front wx') [ -f \"$NEOCHUMBY_ROOT/once\" ] || { touch \"$NEOCHUMBY_ROOT/once\"; ask 'open game'; } ;;\n    \
                     'front game') until grep -q '^game' \"$log\"; do sleep 0.05; done; ask 'open wx' ;;",
                ),
            )],
        );
        run(&root, &[("settings", "wx")], Arc::default());
        assert_eq!(apps_log(&root), ["wx", "game", "wx"]);
        let heard: Vec<String> = log(&root).into_iter().filter(|l| l.starts_with("svc-heard")).collect();
        assert_eq!(heard[..2], ["svc-heard front wx", "svc-heard front game"]);
    }

    #[test]
    fn other_services_and_games_are_not_interrupted() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree_with(
            "nointerrupt",
            &[
                ("wx", "start=true\n", "[ $runs = 1 ] || { end; exit 0; }\nask 'open game'"),
                ("game", "interrupt=false\n", "sleep 1\necho 'game done' >> \"$log\""),
                ("radio", "", "exit 0"),
            ],
            &[
                // On the game in front: refused, as it says interrupt=false.
                ("wx", &listen("    'front game') ask 'open wx' ;;")),
                // Refused: not the start app's service.
                ("radio", &listen("    'front game') ask 'open radio' ;;")),
            ],
        );
        run(&root, &[("settings", "wx")], Arc::default());
        assert_eq!(apps_log(&root), ["wx", "game", "game done", "wx"]);
    }

    #[test]
    fn any_service_may_open_over_the_start_app_only() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let once = "\"$NEOCHUMBY_ROOT/once\"";
        let root = tree_with(
            "anyservice",
            &[
                ("wx", "start=true\n", "[ $runs = 1 ] || { end; exit 0; }\nexec sleep 30"),
                // Opened over wx by its own service; opens the game by hand.
                ("alarm", "", "ask 'open game'"),
                ("game", "", "sleep 1\necho 'game done' >> \"$log\""),
            ],
            &[(
                "alarm",
                &listen(&format!(
                    "    'front wx') [ -f {once} ] || {{ touch {once}; ask 'open alarm'; }} ;;\n    \
                     'front game') ask 'open alarm' ;;"
                )),
            )],
        );
        run(&root, &[("settings", "wx")], Arc::default());
        // Not over the game: alarm isn't the start app's.
        assert_eq!(apps_log(&root), ["wx", "alarm", "game", "game done", "wx"]);
    }

    #[test]
    fn what_the_front_app_asked_wins() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree_with(
            "frontwins",
            &[
                // Asks for an app, then takes its time to exit.
                ("wx", "start=true\n", "ask 'open other'\necho 'wx asked' >> \"$log\"\nexec sleep 30"),
                ("other", "", "end"),
                ("game", "", "exit 0"),
            ],
            &[(
                "wx",
                &listen(
                    "    'front wx') [ -f \"$NEOCHUMBY_ROOT/once\" ] && continue; touch \"$NEOCHUMBY_ROOT/once\"\n      \
                     until grep -q '^wx asked' \"$log\"; do sleep 0.02; done; ask 'open game' ;;",
                ),
            )],
        );
        run(&root, &[("settings", "wx")], Arc::default());
        assert_eq!(apps_log(&root), ["wx", "wx asked", "other"]);
    }

    #[test]
    fn after_the_escape_hatch_services_wait_for_a_hand() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree_with(
            "suppressed",
            &[
                (
                    "wx",
                    "start=true\n",
                    "[ $runs = 1 ] || { end; exit 0; }\necho $$ > \"$NEOCHUMBY_ROOT/pid\"\nexec sleep 30",
                ),
                // Opened by the escape hatch: wx's service can't replace it,
                // until it opens the game by hand.
                ("home", "start=true\n", "sleep 1\necho 'home done' >> \"$log\"\nask 'open game'"),
                ("game", "", "exec sleep 30"),
            ],
            &[(
                "wx",
                &listen(
                    "    'front home') ask 'open wx' ;;\n    \
                     'front game') until grep -q '^game' \"$log\"; do sleep 0.05; done; ask 'open wx' ;;",
                ),
            )],
        );
        let fake = Fake::default();
        let flag = fake.escape.clone();
        let pid_file = root.join("pid");
        std::thread::spawn(move || {
            while !pid_file.exists() {
                neochumby::sleep_ms(10);
            }
            flag.store(true, Ordering::SeqCst);
        });
        run_on(&root, &[("settings", "wx")], fake);
        assert_eq!(apps_log(&root), ["wx", "home", "home done", "game", "wx"]);
    }

    /// The start app and its service pause and resume the player's
    /// service through the session; another app or service can't.
    #[test]
    fn the_start_app_pauses_and_resumes_the_player() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let heard = "\"$NEOCHUMBY_ROOT/heard\"";
        let root = tree_with(
            "player",
            &[
                (
                    "home",
                    "start=true\n",
                    &format!(
                        "echo \"home-env [$NEOCHUMBY_PLAYER]\" >> \"$log\"\n\
                         if [ $runs = 1 ]; then\n  \
                           until grep -q '^radio-heard pause' \"$log\"; do sleep 0.02; done\n  \
                           ask 'open other'; exit 0\n\
                         fi\n\
                         ask 'player toggle'; ask 'player toggle'; ask 'player resume'\n\
                         until [ $(grep -c '^radio-heard [pr]' \"$log\") -ge 4 ]; do sleep 0.02; done\n\
                         touch {heard}; end"
                    ),
                ),
                // Not the start app, nor its service: refused.
                ("other", "", "ask 'player pause'"),
                ("radio", "title=RADIO\nplayer=true\naccess=speaker\n", "exit 0"),
            ],
            &[
                (
                    "home",
                    "while read -r line <&\"$NEOCHUMBY_SESSION\"; do\n  \
                       [ \"$line\" = 'front home' ] && [ ! -f \"$NEOCHUMBY_ROOT/once\" ] || continue\n  \
                       touch \"$NEOCHUMBY_ROOT/once\"\n  \
                       until grep -q '^radio-svc' \"$log\"; do sleep 0.02; done\n  \
                       ask 'player pause'\n\
                     done",
                ),
                ("other", "while read -r line <&\"$NEOCHUMBY_SESSION\"; do ask 'player pause'; done"),
                (
                    "radio",
                    "echo \"radio-env [$NEOCHUMBY_PLAYER]\" >> \"$log\"\n\
                     while read -r line <&\"$NEOCHUMBY_SESSION\"; do echo \"radio-heard $line\" >> \"$log\"; done",
                ),
            ],
        );
        run(&root, &[("settings", "home")], Arc::default());
        let log = log(&root);
        let heard: Vec<&str> =
            log.iter().filter_map(|l| l.strip_prefix("radio-heard ")).filter(|l| !l.starts_with("front")).collect();
        // Paused by home's service; then toggled twice, from paused, and
        // resumed by home.
        assert_eq!(heard, ["pause", "resume", "pause", "resume"]);
        assert!(log.contains(&"home-env [radio]".to_string()), "{log:?}");
        assert!(log.contains(&"radio-env [radio]".to_string()), "{log:?}");
        let apps: Vec<String> =
            apps_log(&root).into_iter().filter(|l| !l.contains("-env") && !l.contains("-heard")).collect();
        assert_eq!(apps, ["home", "other", "home"]);
    }

    /// Without a player, NEOCHUMBY_PLAYER is unset and `player` does
    /// nothing; neither is a request to leave.
    #[test]
    fn without_a_player_player_does_nothing() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree(
            "noplayer",
            &[(
                "home",
                "start=true\n",
                "echo \"home-env [$NEOCHUMBY_PLAYER]\" >> \"$log\"\nask 'player toggle'\nsleep 0.5\n\
                 echo 'home stayed' >> \"$log\"\nend",
            )],
        );
        run(&root, &[], Arc::default());
        assert_eq!(log(&root), ["home", "home-env []", "home stayed"]);
    }

    #[test]
    fn services_restart_and_the_speaker_is_reset() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree_with("restart", &[("wx", "start=true\n", "sleep 1\nend")], &[("wx", "exit 1")]);
        let fake = Fake::default();
        let resets = fake.resets.clone();
        run_on(&root, &[("settings", "wx")], fake);
        // Waits of 50, 100, 200, 200 ... ms within the second wx runs.
        let runs = log(&root).iter().filter(|l| l.starts_with("wx-svc")).count();
        assert!((4..=9).contains(&runs), "{runs} runs");
        // One for each exit, and one as the session ends.
        assert!(resets.load(Ordering::SeqCst) >= runs, "{runs} runs, {resets:?} resets");
    }

    /// The session's own service (neochumby-sync): restarted like an app's,
    /// never told what is in front, and nothing it asks for is done.
    #[test]
    fn a_core_service_is_restarted_and_never_heard() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree("core", &[("wx", "start=true\n", "sleep 1\nend"), ("game", "", "exit 0")]);
        script(
            &root.join("core"),
            "core",
            "if [ $runs = 1 ]; then ask 'open game'; exit 1; fi\n\
             while read -r line <&\"$NEOCHUMBY_SESSION\"; do echo \"core-heard $line\" >> \"$log\"; done",
        );
        let core = [App {
            dir: root.clone(),
            name: "core".parse().unwrap(),
            title: None,
            exec: None,
            color: 0,
            service: Some(root.join("core")),
            needs: apps::Needs::Required,
            start: false,
            interrupt: false,
            button: false,
            companion: false,
            access: Default::default(),
            player: false,
            font: None,
            tap: Vec::new(),
            frontend: None,
            wasm: None,
            catalog: false,
            transition: None,
        }];
        let all = apps::all(&root);
        let start = start::choose(&all, Some(("settings", "wx"))).expect("a start app");
        let fake = Fake { root: Some(root.clone()), ..Fake::default() };
        Session::new(&all, &core, &root, start, None, fake, timing()).run();
        assert_eq!(apps_log(&root).into_iter().filter(|l| !l.starts_with("core")).collect::<Vec<_>>(), ["wx"]);
        assert!(log(&root).iter().filter(|l| *l == "core").count() >= 2, "restarted: {:?}", log(&root));
        assert!(!log(&root).iter().any(|l| l.starts_with("core-heard")), "told: {:?}", log(&root));
    }

    #[test]
    fn a_dead_service_leaves_another_player_alone() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree_with("holder", &[("wx", "start=true\n", "sleep 1\nend")], &[("wx", "exit 1")]);
        let fake = Fake { holder: Some(1), ..Fake::default() };
        let resets = fake.resets.clone();
        run_on(&root, &[("settings", "wx")], fake);
        assert!(log(&root).iter().filter(|l| l.starts_with("wx-svc")).count() >= 2);
        // Only as the session ends.
        assert_eq!(resets.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn services_stop_with_the_session() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let pid = "\"$NEOCHUMBY_ROOT/pid\"";
        let root = tree_with(
            "stop",
            &[("wx", "start=true\n", &format!("while [ ! -f {pid} ]; do sleep 0.05; done\nend"))],
            // It and what it started.
            &[("wx", &format!("sleep 30 &\necho $! > {pid}.new\nmv {pid}.new {pid}\nwait"))],
        );
        run(&root, &[("settings", "wx")], Arc::default());
        gone(&root.join("pid"));
    }

    #[test]
    fn a_restart_ends_the_front_app_and_the_services_and_closes_the_button() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tree_with(
            "devrestart",
            &[("home", "start=true\n", "sleep 30 &\necho $! > \"$NEOCHUMBY_ROOT/pid\"\nwait")],
            &[("home", "sleep 30 &\necho $! > \"$NEOCHUMBY_ROOT/svc-pid\"\nwait")],
        );
        // The button is held by the session: closed as the loop ends, once
        // what the app started is gone.
        let fake = Fake { gone_at_close: Some(root.join("pid")), ..with_button() };
        let (flag, resets, closed) = (fake.restart.clone(), fake.resets.clone(), fake.closed.clone());
        let (pid_file, svc_pid) = (root.join("pid"), root.join("svc-pid"));
        std::thread::spawn(move || {
            while !pid_file.exists() || !svc_pid.exists() {
                neochumby::sleep_ms(10);
            }
            flag.store(true, Ordering::SeqCst);
        });
        assert_eq!(run_timed(&root, &[], fake, timing()), Ended::Restart);
        assert_eq!(apps_log(&root), ["home"]);
        // The app, its service, and what each started: all gone, the button
        // closed, and the speaker put back.
        gone(&root.join("pid"));
        gone(&root.join("svc-pid"));
        assert!(closed.load(Ordering::SeqCst), "the button wasn't closed at the restart");
        assert_eq!(resets.load(Ordering::SeqCst), 1);
    }
}
