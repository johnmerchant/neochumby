//! Transitions: an animation from one app's screen to the next app's,
//! played by a program the owner chooses.
//!
//! An app provides one by naming a binary in its manifest's `transition`;
//! `transition=<app>` in this Chumby's settings from its neochumbyd, else in
//! the stick's neochumby/state/neochumby.conf, chooses it, as `player` is
//! chosen (player.rs). `transition_effect=` passes the program a name, as
//! NEOCHUMBY_EFFECT, read at each switch. Unset, apps switch as they always
//! have, with no animation.
//!
//! It needs the LCD controller's overlay (the graphic window): /dev/fb1, the
//! screen's size and layout, and /proc/driver/imxfb/window, which sets it. The
//! window is off unless this file says otherwise. The kernel's own patch turns
//! it off when the file is closed, however that happens, and if nothing has
//! been written to it for 8 s, so a session that dies or hangs doesn't leave
//! it over the screen. The window and the screen must have the same depth
//! (the manual, 26.1.2): an app that leaves fb0 at another depth gets no
//! animation, and the kernel won't show the window over it either.
//!
//! Apps clear the screen as they exit, before the session knows they're going,
//! so while an app runs the session keeps a copy of its screen, [`KEEP`] old at
//! most, passing over a blank one (but for a cursor). As the app leaves, that goes into the
//! overlay and the window comes on, opaque, so the screen holds still while
//! the next app starts and draws underneath, unseen. Once its screen has settled
//! (it changed, then held still for two looks, or [`SETTLE`] passed), the
//! session runs the transition program, jailed as its app with nothing
//! beyond its own directory and /tmp (none of its app's `access`, and no
//! network: it's handed pictures of other apps), and NEOCHUMBY_FROM and NEOCHUMBY_TO
//! naming the two apps. On its stdin it gets two pictures, the screen as the
//! first app left it and as the second has drawn it, each 320x240 RGB565,
//! little-endian, a line after another (153,600 bytes), and then end of file.
//! What it writes to stdout is the stream neochumby_sys::overlay describes,
//! acted on as it arrives, so it paces itself: whole frames, or the window's
//! alpha, place and colour key with only the pixels that change, the app
//! showing live through it. When it closes stdout, or after [`LONGEST`], it's
//! ended with whatever it started, and the window goes off, which shows the
//! app beneath. If it dies, or writes what isn't that stream, that's the same.
//!
//! An app that draws nothing within [`FIRST_DRAW`] gets no animation: the
//! window goes off, and the screen is the app's. Whatever happens next (the
//! app exits, the escape hatch, a service's request) cuts a transition short
//! first. Taps while the screen is covered go to the new app, as always.
//!
//! The work runs on a thread of its own, so the session's loop carries on
//! watching the app, the button and the services meanwhile. It's told to stop,
//! and waited on, with atomics. The screen is read with pread; the overlay is
//! mapped once, for as long as the session runs (DeviceMap).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use neochumby::apps::{App, WASM_ENV, WASM_TRUSTED_ENV};
use neochumby::{conf, service, session};
use neochumby_sys::jail::Process;
use neochumby_sys::mm::DeviceMap;
use neochumby_sys::overlay::{self, FRAME, Fill, KEY_RGB666, Place, W};
use neochumby_sys::time::thread_cpu;

use crate::child;
use crate::jail::{self, Role};

/// How long the next app has to draw something.
const FIRST_DRAW: Duration = Duration::from_secs(2);
/// How long after its first change the screen is taken as it is, held
/// still or not (an app that animates from the start).
const SETTLE: Duration = Duration::from_millis(600);
/// How often the screen is looked at while it settles.
const LOOK_MS: u32 = 40;
/// The longest a program may play.
const LONGEST: Duration = Duration::from_secs(3);
/// Between SIGTERM and SIGKILL, when the program is ended.
const PATIENCE: Duration = Duration::from_millis(200);
/// How long stopping a transition is waited for.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// How old the kept copy of the screen may be. Reading it costs a read of
/// uncached memory, on the session's loop.
const KEEP: Duration = Duration::from_millis(250);
/// The most pixels a text cursor has: a cell of the largest font, 16x32.
const CURSOR: usize = 16 * 32;
/// The only depth the overlay has.
const DEPTH: &str = "16";
/// What's read in at once from a program: more than a frame and its record.
const STREAM: usize = FRAME * 2;

/// The app `choice` names (where the name came from, and the name), if
/// it may provide the transition here; else none, with why logged.
pub fn choose<'a>(apps: &'a [App], choice: Option<(&str, &str)>) -> Option<&'a App> {
    let (from, name) = choice?;
    let why = match apps.iter().find(|a| a.name == name) {
        None => "no such app here",
        Some(a) if a.transition.is_none() => "its manifest names no transition",
        Some(a) if !a.runnable() => "it needs a paired neochumbyd",
        Some(a) => return Some(a),
    };
    eprintln!("neochumby: transition={name} ({from}) can't be the transition: {why}");
    None
}

/// Where the screen and its overlay are: the Chumby's, or a test's.
#[derive(Clone, Debug)]
pub struct Screens {
    pub fb: PathBuf,
    pub overlay: PathBuf,
    /// Sets the window, and turns it off when closed.
    pub window: PathBuf,
    /// The screen's depth now, in bits.
    pub depth: PathBuf,
}

impl Default for Screens {
    fn default() -> Screens {
        Screens {
            fb: "/dev/fb0".into(),
            overlay: "/dev/fb1".into(),
            window: "/proc/driver/imxfb/window".into(),
            depth: "/sys/class/graphics/fb0/bits_per_pixel".into(),
        }
    }
}

impl Screens {
    /// An error unless the screen has the overlay's depth.
    fn check_depth(&self) -> io::Result<()> {
        let depth = std::fs::read_to_string(&self.depth)?;
        match depth.trim() {
            DEPTH => Ok(()),
            d => Err(io::Error::other(format!("the screen is at {d} bits, the overlay at {DEPTH}"))),
        }
    }
}

/// What the window is set to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Setting {
    place: Place,
    alpha: u8,
    key: bool,
}

impl Setting {
    /// Opaque, over everything: fb1 shows instead of fb0.
    const COVER: Setting = Setting { place: Place::FULL, alpha: 255, key: false };

    fn line(&self) -> String {
        let Place { x, y, w, h, start } = self.place;
        format!(
            "on=1 alpha={} key_on={} key={KEY_RGB666:#08x} x={x} y={y} w={w} h={h} start={start}\n",
            self.alpha, self.key as u8
        )
    }
}

/// The window's file, open: while it is, the window may be on. Dropped, or
/// the session gone, it's off.
struct Window {
    file: File,
}

impl Window {
    fn open(screens: &Screens) -> io::Result<Window> {
        Ok(Window { file: OpenOptions::new().read(true).write(true).open(&screens.window)? })
    }

    /// Takes effect at the next frame. Writing it again, changed or not, is
    /// what keeps the window on.
    fn set(&mut self, s: &Setting) -> io::Result<()> {
        self.write(s.line().as_bytes())
    }

    fn off(&mut self) -> io::Result<()> {
        self.write(b"on=0\n")
    }

    /// One write from the top: a /proc file of this kind has no pwrite.
    fn write(&mut self, line: &[u8]) -> io::Result<()> {
        self.file.seek(io::SeekFrom::Start(0))?;
        self.file.write_all(line)
    }

    /// What the kernel says of it, for the log.
    fn status(&mut self) -> String {
        let mut b = [0; 160];
        let n = self.file.seek(io::SeekFrom::Start(0)).and_then(|_| self.file.read(&mut b)).unwrap_or(0);
        String::from_utf8_lossy(&b[..n]).trim().to_string()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if let Err(e) = self.off() {
            eprintln!("neochumby: turning the overlay off: {e}");
        }
    }
}

/// The chosen transition, on a screen with an overlay.
pub struct Transitions {
    app: App,
    exe: PathBuf,
    root: PathBuf,
    screens: Screens,
    overlay: Arc<Mutex<DeviceMap>>,
    /// The server's `transition_effect`, if it set one.
    effect: Option<String>,
    /// The screen, as an app last had something on it, and when it was read,
    /// and what the next read goes in.
    kept: Vec<u8>,
    kept_at: Option<Instant>,
    spare: Vec<u8>,
    fb: Option<File>,
}

impl Transitions {
    /// `app`'s transition on `screens`, if they have an overlay. Opening and
    /// closing the window's file turns off one a session that died left on.
    pub fn new(app: &App, root: &Path, screens: Screens, effect: Option<String>) -> Option<Transitions> {
        let exe = app.transition.clone()?;
        let found = Window::open(&screens).and_then(|window| {
            drop(window);
            let f = OpenOptions::new().read(true).write(true).open(&screens.overlay)?;
            DeviceMap::new(f, FRAME)
        });
        let overlay = match found {
            Ok(m) => m,
            Err(e) => {
                eprintln!(
                    "neochumby: no transitions: the screen has no overlay ({}, {}: {e})",
                    screens.overlay.display(),
                    screens.window.display()
                );
                return None;
            }
        };
        eprintln!("neochumby: transitions by {}", app.name);
        Some(Transitions {
            app: app.clone(),
            exe,
            root: root.to_path_buf(),
            screens,
            overlay: Arc::new(Mutex::new(overlay)),
            effect,
            kept: Vec::new(),
            kept_at: None,
            spare: vec![0; FRAME],
            fb: None,
        })
    }

    /// Called often while an app runs: keeps a copy of the screen, every
    /// [`KEEP`], unless it's [`blank`] (an app clearing it as it exits).
    pub fn keep_screen(&mut self) {
        if self.kept_at.is_some_and(|at| at.elapsed() < KEEP) {
            return;
        }
        self.kept_at = Some(Instant::now());
        if self.fb.is_none() {
            self.fb = File::open(&self.screens.fb).ok();
        }
        let Some(fb) = &self.fb else { return };
        if fb.read_exact_at(&mut self.spare, 0).is_err() {
            return;
        }
        if !blank(&self.spare) {
            std::mem::swap(&mut self.kept, &mut self.spare);
            if self.spare.len() != FRAME {
                self.spare = vec![0; FRAME];
            }
        }
    }

    /// Holds the screen as it is, as `from` leaves; None, and the screen as
    /// it was, if it can't. The kept copy is `from`'s: the next app starts
    /// with none, so it's never shown as another's.
    pub fn cover(&mut self, from: &str) -> Option<Covered> {
        let kept = std::mem::take(&mut self.kept);
        let cover = || -> io::Result<Covered> {
            self.screens.check_depth()?;
            let fb = File::open(&self.screens.fb)?;
            // As it is now, the next app's changes are looked for against.
            let now = read_screen(&fb)?;
            let px = if kept.len() == FRAME { kept } else { now.clone() };
            let mut window = Window::open(&self.screens)?;
            let mut map = self.overlay.lock().unwrap_or_else(|e| e.into_inner());
            for (o, p) in map.as_u16_mut().iter_mut().zip(px.as_chunks::<2>().0) {
                *o = overlay::clear_of_key(u16::from_le_bytes(*p));
            }
            drop(map);
            window.set(&Setting::COVER)?;
            Ok(Covered {
                from: from.to_string(),
                px,
                now,
                fb,
                overlay: self.overlay.clone(),
                window,
                screens: self.screens.clone(),
            })
        };
        cover().inspect_err(|e| eprintln!("neochumby: covering the screen: {e}")).ok()
    }

    fn effect(&self) -> Option<String> {
        self.effect.clone().or_else(|| conf::get(conf::CONF, "transition_effect")).filter(|v| conf::valid_value(v))
    }
}

/// Whether a screen is one colour but for a terminal's cursor at most: what an
/// app leaves behind as it exits, or a text one's terminal before it draws.
fn blank(px: &[u8]) -> bool {
    let px = px.as_chunks::<2>().0;
    let Some(ground) = px.last() else { return true };
    px.iter().filter(|p| *p != ground).nth(CURSOR).is_none()
}

fn read_screen(f: &File) -> io::Result<Vec<u8>> {
    let mut px = vec![0; FRAME];
    f.read_exact_at(&mut px, 0)?;
    Ok(px)
}

/// The screen held in the overlay. Dropped, the window is off.
pub struct Covered {
    from: String,
    px: Vec<u8>,
    /// The screen itself as it was covered: often blank, the app gone.
    now: Vec<u8>,
    fb: File,
    overlay: Arc<Mutex<DeviceMap>>,
    window: Window,
    screens: Screens,
}

impl Covered {
    /// Plays `t` into the app `to` (opened, and drawing beneath) on a
    /// thread of its own, until it ends or the result is dropped.
    pub fn play(self, t: &Transitions, to: &str) -> Playing {
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let (s, d) = (stop.clone(), done.clone());
        let program = Program {
            app: t.app.clone(),
            exe: t.exe.clone(),
            root: t.root.clone(),
            to: to.to_string(),
            effect: t.effect(),
        };
        std::thread::spawn(move || {
            neochumby_sys::process::lower_priority(5);
            let mut covered = self;
            if let Err(e) = covered.run(&program, &s) {
                eprintln!("neochumby: transition {}: {e}; no animation", program.app.name);
            }
            if let Err(e) = covered.window.off() {
                eprintln!("neochumby: turning the overlay off: {e}");
            }
            eprintln!("neochumby: the overlay after that: {}", covered.window.status());
            drop(covered);
            d.store(true, Ordering::SeqCst);
        });
        Playing { stop, done }
    }

    fn run(&mut self, p: &Program, stop: &AtomicBool) -> io::Result<()> {
        let started = Instant::now();
        let mut settle = Settle::new(&self.now);
        let to = loop {
            neochumby::sleep_ms(LOOK_MS);
            if stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            self.screens.check_depth()?;
            self.window.set(&Setting::COVER)?;
            let mut px = read_screen(&self.fb)?;
            // Cleared, with nothing drawn yet: as if it hadn't changed.
            if settle.changed.is_none() && blank(&px) {
                px.copy_from_slice(&self.now);
            }
            match settle.look(px, started.elapsed()) {
                Look::Wait => {}
                Look::Nothing => {
                    eprintln!("neochumby: transition: {} drew nothing; no animation", p.to);
                    return Ok(());
                }
                Look::Settled(px) => break px,
            }
        };
        let (mut ours_in, theirs_in) = UnixStream::pair()?;
        let (mut ours_out, theirs_out) = UnixStream::pair()?;
        let mut child = p.spawn(&self.from, theirs_in, theirs_out)?;
        ours_in.set_nonblocking(true)?;
        ours_out.set_nonblocking(true)?;
        let input = [self.px.as_slice(), to.as_slice()].concat();
        let began = Instant::now();
        let cpu = thread_cpu();
        let mut map = self.overlay.lock().unwrap_or_else(|e| e.into_inner());
        let mut player =
            Player { map: &mut map, window: &mut self.window, next: Setting::COVER, showing: false, frames: 0 };
        let pumped = pump(&mut ours_in, &mut ours_out, &input, stop, began + LONGEST, &mut player);
        let frames = player.frames;
        drop(map);
        let spent = thread_cpu().saturating_sub(cpu);
        let _ = child::end(&mut child, PATIENCE);
        pumped?;
        eprintln!(
            "neochumby: transition {} -> {}: {frames} frames in {} ms, {} us of the session's CPU a frame, {} ms waiting for the screen",
            self.from,
            p.to,
            began.elapsed().as_millis(),
            spent.as_micros() / frames.max(1) as u128,
            began.duration_since(started).as_millis(),
        );
        Ok(())
    }
}

/// What the program asks of the overlay, checked and done.
struct Player<'a> {
    map: &'a mut DeviceMap,
    window: &'a mut Window,
    next: Setting,
    /// A `Show` hasn't been acted on.
    showing: bool,
    frames: u32,
}

impl Player<'_> {
    fn apply(&mut self, c: overlay::Command) -> io::Result<()> {
        let bad = |what: String| io::Error::new(io::ErrorKind::InvalidData, what);
        match c {
            overlay::Command::Frame(px) => {
                for (o, p) in self.map.as_u32_mut().iter_mut().zip(px.as_chunks::<4>().0) {
                    *o = u32::from_le_bytes(*p);
                }
            }
            overlay::Command::Fill(f) => {
                if !f.check() {
                    return Err(bad(format!("a fill off the overlay: {f:?}")));
                }
                let Fill { x, y, w, h, colour } = f;
                let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
                let px = self.map.as_u16_mut();
                for row in y..y + h {
                    px[row * W + x..row * W + x + w].fill(colour);
                }
            }
            overlay::Command::Place(p) => {
                if !p.check() {
                    return Err(bad(format!("a place the window can't have: {p:?}")));
                }
                self.next.place = p;
            }
            overlay::Command::Alpha(a) => self.next.alpha = a,
            overlay::Command::Key(on) => self.next.key = on,
            overlay::Command::Show => self.showing = true,
        }
        Ok(())
    }

    /// Acts on a `Show`, after all that's come so far: setting the window waits
    /// for the screen's next frame, and a program ahead of that is skipped over.
    fn show(&mut self) -> io::Result<()> {
        if std::mem::take(&mut self.showing) {
            self.window.set(&self.next)?;
            self.frames += 1;
        }
        Ok(())
    }
}

/// A transition playing. Dropped, it's stopped and waited for.
pub struct Playing {
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
}

impl Drop for Playing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + STOP_WAIT;
        while !self.done.load(Ordering::SeqCst) && Instant::now() < deadline {
            neochumby::sleep_ms(10);
        }
    }
}

/// The transition program, for one switch.
struct Program {
    app: App,
    exe: PathBuf,
    root: PathBuf,
    to: String,
    effect: Option<String>,
}

impl Program {
    /// Starts it with `stdin` and `stdout`, jailed as its app unless jails
    /// are off.
    fn spawn(&self, from: &str, stdin: UnixStream, stdout: UnixStream) -> io::Result<Process> {
        let mut env =
            vec![("NEOCHUMBY_FROM".to_string(), from.to_string()), ("NEOCHUMBY_TO".to_string(), self.to.clone())];
        if let Some(e) = &self.effect {
            env.push(("NEOCHUMBY_EFFECT".to_string(), e.clone()));
        }
        if jail::jailed(&self.app) {
            let given = jail::Given { stdio: Some((stdin.as_raw_fd(), stdout.as_raw_fd())), ..Default::default() };
            return jail::start(&self.app, &self.exe, Role::Transition, &self.root, env, &[], given);
        }
        // Root and unjailed, as child.rs runs an app, and without what the
        // session tells only the apps it means to.
        let mut cmd = Command::new(&self.exe);
        cmd.current_dir(&self.app.dir).env("NEOCHUMBY_ROOT", &self.root).env("HOME", "/tmp");
        cmd.env_remove(session::PLAYER_ENV).env_remove(WASM_ENV).env_remove(WASM_TRUSTED_ENV);
        cmd.env_remove(service::CLIENTS_ENV).env_remove(service::FRONTEND_ENV).env_remove(service::LISTENER_ENV);
        cmd.envs(env);
        cmd.stdin(Stdio::from(OwnedFd::from(stdin))).stdout(Stdio::from(OwnedFd::from(stdout))).process_group(0);
        Ok(Process::from(cmd.spawn()?))
    }
}

/// Writes `input` to the program and does what it writes back to `player`,
/// until it closes its output, `stop` or `deadline`. Both streams are
/// non-blocking, so neither end can hold up the other: a program may write
/// before it has read everything.
fn pump(
    to: &mut UnixStream,
    from: &mut UnixStream,
    input: &[u8],
    stop: &AtomicBool,
    deadline: Instant,
    player: &mut Player,
) -> io::Result<()> {
    let mut written = 0;
    let mut buf = vec![0; STREAM];
    let mut got = 0;
    while !stop.load(Ordering::SeqCst) && Instant::now() < deadline {
        let mut busy = false;
        if written < input.len() {
            match to.write(&input[written..]) {
                Ok(n) => {
                    written += n;
                    busy = true;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                // It stopped reading: it has what it wanted.
                Err(_) => written = input.len(),
            }
            if written == input.len() {
                let _ = to.shutdown(std::net::Shutdown::Write);
            }
        }
        match from.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => {
                got += n;
                busy = true;
                let mut used = 0;
                while let Some((c, n)) = overlay::next(&buf[used..got])
                    .map_err(|op| io::Error::new(io::ErrorKind::InvalidData, format!("no record starts {op:#x}")))?
                {
                    player.apply(c)?;
                    used += n;
                }
                buf.copy_within(used..got, 0);
                got -= used;
                player.show()?;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
        if !busy {
            neochumby::sleep_ms(4);
        }
    }
    Ok(())
}

/// Waiting for the next app's screen: whether it has drawn, and settled.
struct Settle<'a> {
    from: &'a [u8],
    /// When it first changed, and how it looked last.
    changed: Option<Duration>,
    last: Vec<u8>,
    /// Looks in a row that found it as it was.
    still: u32,
}

#[derive(Debug, PartialEq, Eq)]
enum Look {
    Wait,
    /// It drew nothing within FIRST_DRAW.
    Nothing,
    Settled(Vec<u8>),
}

impl<'a> Settle<'a> {
    fn new(from: &'a [u8]) -> Settle<'a> {
        Settle { from, changed: None, last: Vec::new(), still: 0 }
    }

    /// The screen `px`, `at` since the app was opened.
    fn look(&mut self, px: Vec<u8>, at: Duration) -> Look {
        let Some(changed) = self.changed else {
            if px != self.from {
                self.changed = Some(at);
                self.last = px;
            } else if at >= FIRST_DRAW {
                return Look::Nothing;
            }
            return Look::Wait;
        };
        self.still = if px == self.last { self.still + 1 } else { 0 };
        if self.still >= 2 || at - changed >= SETTLE {
            return Look::Settled(px);
        }
        self.last = px;
        Look::Wait
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use neochumby::apps::{Access, Needs};

    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn the_next_screen_settles_or_is_taken_as_it_is() {
        let from = vec![0u8; 4];
        let (a, b) = (vec![1u8; 4], vec![2u8; 4]);
        let mut s = Settle::new(&from);
        assert_eq!(s.look(from.clone(), ms(40)), Look::Wait);
        assert_eq!(s.look(a.clone(), ms(80)), Look::Wait);
        assert_eq!(s.look(b.clone(), ms(120)), Look::Wait, "still drawing");
        assert_eq!(s.look(b.clone(), ms(160)), Look::Wait);
        assert_eq!(s.look(b.clone(), ms(200)), Look::Settled(b.clone()), "held still twice");

        let mut s = Settle::new(&from);
        assert_eq!(s.look(from.clone(), FIRST_DRAW), Look::Nothing);

        // An app that never holds still is taken SETTLE after it first drew.
        let mut s = Settle::new(&from);
        assert_eq!(s.look(a.clone(), ms(100)), Look::Wait);
        let mut at = 100;
        let mut look = Look::Wait;
        while look == Look::Wait {
            at += 40;
            look = s.look(vec![at as u8; 4], ms(at));
        }
        assert!(at >= 100 + SETTLE.as_millis() as u64 && at < 140 + SETTLE.as_millis() as u64, "{at}");
    }

    fn scratch(test: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("neochumby-transition-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A screen and an overlay as plain files.
    fn screens(dir: &Path) -> Screens {
        std::fs::write(dir.join("fb0"), vec![0x11; FRAME]).unwrap();
        std::fs::write(dir.join("fb1"), vec![0; FRAME]).unwrap();
        std::fs::write(dir.join("window"), "on=0\n").unwrap();
        std::fs::write(dir.join("depth"), "16\n").unwrap();
        Screens { fb: dir.join("fb0"), overlay: dir.join("fb1"), window: dir.join("window"), depth: dir.join("depth") }
    }

    fn app(dir: &Path, script: &str) -> App {
        let exe = dir.join("wipe");
        std::fs::write(&exe, format!("#!/bin/sh\n{script}")).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        App {
            dir: dir.to_path_buf(),
            name: "wipes".parse().unwrap(),
            title: None,
            exec: None,
            color: 0,
            service: None,
            companion: false,
            needs: Needs::Nothing,
            start: false,
            interrupt: true,
            button: false,
            player: false,
            transition: Some(exe),
            access: Access::NONE,
            font: None,
            tap: Vec::new(),
            frontend: None,
            wasm: None,
            catalog: false,
        }
    }

    /// A screen with something on it.
    fn drawn(c: u8) -> Vec<u8> {
        [vec![c; FRAME / 2], vec![c + 1; FRAME / 2]].concat()
    }

    /// The window's setting: the fake file's first line.
    fn window(s: &Screens) -> String {
        std::fs::read_to_string(&s.window).unwrap().lines().next().unwrap().to_string()
    }

    /// Covers, the next app draws, and it plays until the program is done.
    fn play(dir: &Path, s: &Screens, script: &str) {
        let a = app(dir, script);
        let mut t = Transitions::new(&a, dir, s.clone(), None).expect("an overlay");
        let covered = t.cover("home").expect("covered");
        assert!(window(s).starts_with("on=1 alpha=255 key_on=0"), "{}", window(s));
        assert_eq!(std::fs::read(dir.join("fb1")).unwrap(), vec![0x11; FRAME], "the screen, held");
        std::fs::write(&s.fb, drawn(0x44)).unwrap();
        let playing = covered.play(&t, "doom");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !playing.done.load(Ordering::SeqCst) && Instant::now() < deadline {
            neochumby::sleep_ms(20);
        }
        assert!(playing.done.load(Ordering::SeqCst));
    }

    #[test]
    fn the_stream_drives_the_overlay_and_the_window_ends_off() {
        let dir = scratch("plays");
        let s = screens(&dir);
        // Checks what it was given, fills a rectangle, moves the window,
        // then a whole frame of what it was given last.
        let script = format!(
            r#"test "$NEOCHUMBY_FROM $NEOCHUMBY_TO" = "home doom" || exit 1
cat > "{d}/in"
printf 'R\000\000\000\000\002\000\001\000\125\125'
printf 'A\100K\001P\020\000\000\000\060\001\360\000\000\000\000\000S'
printf 'F'; tail -c {FRAME} "{d}/in"; printf S
printf 'A\100' > "{d}/done"
"#,
            d = dir.display()
        );
        play(&dir, &s, &script);
        assert_eq!(std::fs::read(dir.join("in")).unwrap(), [vec![0x11; FRAME], drawn(0x44)].concat());
        assert_eq!(std::fs::read(dir.join("fb1")).unwrap(), drawn(0x44), "the last frame");
        assert!(dir.join("done").exists());
        assert_eq!(window(&s), "on=0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cleared_screen_is_not_the_next_apps() {
        let dir = scratch("cleared");
        let s = screens(&dir);
        let a = app(&dir, "cat > in\n");
        let mut t = Transitions::new(&a, &dir, s.clone(), None).unwrap();
        let covered = t.cover("home").unwrap();
        let mut cleared = vec![0; FRAME];
        cleared[..16].fill(0xff);
        std::fs::write(&s.fb, &cleared).unwrap();
        let playing = covered.play(&t, "clock");
        neochumby::sleep_ms(400);
        assert!(!dir.join("in").exists(), "played into a cleared screen");
        std::fs::write(&s.fb, drawn(0x44)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !playing.done.load(Ordering::SeqCst) && Instant::now() < deadline {
            neochumby::sleep_ms(20);
        }
        assert_eq!(std::fs::read(dir.join("in")).unwrap()[FRAME..], drawn(0x44));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fill_shows_only_where_it_was_asked() {
        let dir = scratch("fill");
        let s = screens(&dir);
        play(&dir, &s, "cat >/dev/null\nprintf 'R\\000\\000\\000\\000\\002\\000\\001\\000\\125\\125S'\n");
        let fb1 = std::fs::read(dir.join("fb1")).unwrap();
        assert_eq!(&fb1[..6], &[0x55, 0x55, 0x55, 0x55, 0x11, 0x11]);
        assert_eq!(window(&s), "on=0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_goes_wrong_ends_with_the_window_off() {
        for (name, script) in [
            // Crashes, part way through a frame.
            ("crash", "cat >/dev/null\nprintf 'F123'\nkill -SEGV $$\n"),
            // Writes something that isn't the stream.
            ("garbage", "cat >/dev/null\nprintf 'hello'\n"),
            // Asks for a window the controller can't have: off the right.
            ("place", "cat >/dev/null\nprintf 'P\\020\\000\\000\\000\\100\\001\\360\\000\\000\\000\\000\\000S'\n"),
            // Fills off the overlay.
            ("fill", "cat >/dev/null\nprintf 'R\\000\\001\\000\\000\\377\\377\\001\\000\\125\\125S'\n"),
            // Exits at once, without reading.
            ("exits", "exit 3\n"),
        ] {
            let dir = scratch(name);
            let s = screens(&dir);
            play(&dir, &s, script);
            assert_eq!(window(&s), "on=0", "{name}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_program_that_hangs_is_cut_short() {
        let dir = scratch("hangs");
        let s = screens(&dir);
        let a = app(&dir, "exec sleep 30\n");
        let mut t = Transitions::new(&a, &dir, s.clone(), None).unwrap();
        let covered = t.cover("home").unwrap();
        std::fs::write(&s.fb, drawn(0x44)).unwrap();
        let start = Instant::now();
        let playing = covered.play(&t, "doom");
        neochumby::sleep_ms(300);
        drop(playing);
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        assert_eq!(window(&s), "on=0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn another_depth_gets_no_animation() {
        let dir = scratch("depth");
        let s = screens(&dir);
        let a = app(&dir, "touch ran\n");
        let mut t = Transitions::new(&a, &dir, s.clone(), None).unwrap();
        // As one app leaves, at another depth: not covered at all.
        std::fs::write(&s.depth, "8\n").unwrap();
        assert!(t.cover("home").is_none());
        assert_eq!(window(&s), "on=0");
        // Or the next app sets it while the screen is covered.
        std::fs::write(&s.depth, "16\n").unwrap();
        let covered = t.cover("home").unwrap();
        std::fs::write(&s.depth, "8\n").unwrap();
        std::fs::write(&s.fb, drawn(0x44)).unwrap();
        let playing = covered.play(&t, "doom");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !playing.done.load(Ordering::SeqCst) && Instant::now() < deadline {
            neochumby::sleep_ms(20);
        }
        assert!(playing.done.load(Ordering::SeqCst));
        assert_eq!(window(&s), "on=0");
        assert!(!dir.join("ran").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_screen_is_kept_as_an_app_last_had_it() {
        let dir = scratch("kept");
        let s = screens(&dir);
        let a = app(&dir, "cat >/dev/null\n");
        let mut t = Transitions::new(&a, &dir, s.clone(), None).unwrap();
        // An app's screen, and then it clears it as it exits.
        let drawn = drawn(0x11);
        std::fs::write(&s.fb, &drawn).unwrap();
        t.keep_screen();
        t.kept_at = None;
        // A text app's terminal is left with a cursor, top left.
        let mut cleared = vec![0; FRAME];
        cleared[..16].fill(0xff);
        std::fs::write(&s.fb, &cleared).unwrap();
        t.keep_screen();
        let covered = t.cover("clock").unwrap();
        assert_eq!(std::fs::read(&s.overlay).unwrap(), drawn, "what it had drawn is held");
        assert_eq!(covered.now, cleared, "the next app is looked for against the blank");
        drop(covered);
        // The next app drew nothing: the one before's isn't shown as its.
        t.kept_at = None;
        t.keep_screen();
        drop(t.cover("doom").unwrap());
        assert_eq!(std::fs::read(&s.overlay).unwrap(), cleared);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_an_overlay_nothing_plays() {
        let dir = scratch("none");
        let s = screens(&dir);
        let a = app(&dir, "exit 0\n");
        assert!(Transitions::new(&a, &dir, s.clone(), None).is_some());
        std::fs::remove_file(&s.window).unwrap();
        assert!(Transitions::new(&a, &dir, s, None).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_an_app_with_a_transition_is_chosen() {
        let dir = scratch("choose");
        let apps = vec![app(&dir, ""), App { transition: None, name: "home".parse().unwrap(), ..app(&dir, "") }];
        assert_eq!(choose(&apps, Some(("settings", "wipes"))).map(|a| a.name.as_str()), Some("wipes"));
        assert!(choose(&apps, Some(("settings", "home"))).is_none());
        assert!(choose(&apps, Some(("settings", "gone"))).is_none());
        assert!(choose(&apps, None).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_settings_line_is_what_the_kernel_reads() {
        let line = Setting { place: Place { x: 16, y: 0, w: 304, h: 240, start: 0 }, alpha: 128, key: true }.line();
        assert_eq!(line, "on=1 alpha=128 key_on=1 key=0x180318 x=16 y=0 w=304 h=240 start=0\n");
    }
}
