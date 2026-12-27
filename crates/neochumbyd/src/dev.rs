//! The developer link's server side (neochumby_proto::dev): a paired
//! Chumby's log, kept here, and the restarts and screenshots asked of it.
//!
//!   neochumbyd log NAME [-f]       its log; -f follows it
//!   neochumbyd restart NAME        its session starts again, from the tree
//!   neochumbyd shot NAME OUT.png   its screen
//!   neochumbyd tap NAME X Y [--hold MS]       a touch, if it is set dev=on
//!   neochumbyd button NAME press|release|tap  its top button, likewise
//!
//! In the state directory:
//!
//!   logs/<name>, logs/<name>.1     its last [`LOG_LINES`] lines at most:
//!                                  logs/<name> until it has half, then it
//!                                  becomes logs/<name>.1
//!   dev/<name>/restart, shot       asked of it by the commands; the daemon
//!                                  removes each once it has asked the
//!                                  Chumby, so a command that sees its file
//!                                  stay knows the Chumby isn't connected
//!   dev/<name>/shot.png, shot.err  the screenshot, or why there's none
//!   dev/<name>/input               a tap or a button asked of it, one at
//!                                  a time ([`input_line`]), taken as the
//!                                  others are
//!   dev/<name>/input.done, .err    the Chumby did it, or why not
//!   dev/<name>/sync.round          a sync round is running ([`round_runs`]),
//!                                  so a `neochumbyd sync` waits for the next
//!
//! Input goes only to a Chumby whose settings say `dev=on`
//! (neochumby_proto::Settings::dev), checked by the command, by the
//! daemon as it takes the request, and by the Chumby, to which the daemon
//! sends its settings again first. Off by default: registering a Chumby lets
//! its server see what it does, and drive it only once its owner says so.
//!
//! The commands and the daemon share only these files:
//! whoever may write the state directory may use them, and nothing listens
//! anywhere new. Only a registered Chumby has a link, over the session its key
//! authenticates, and what it sends is bounded: lines are cut to
//! neochumby_proto::dev::MAX_LINE and cleaned of control characters, a
//! Chumby's log takes at most [`LOG_RATE`] bytes a second (more is
//! dropped, and a line says how much) and [`LOG_LINES`] lines on disk, and
//! a screen is accepted only when asked for, at most MAX_SHOT_PIXELS, and
//! within [`SHOT_TIMEOUT`].

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use neochumby_proto::dev::{Input, ShotIn, clean_line};
use neochumby_proto::{Msg, Name, Session, version};

use crate::api::Api;
use crate::png;

/// The most lines kept of each Chumby's log.
pub const LOG_LINES: usize = 2000;
/// Bytes of log a second a Chumby may send, on average...
pub const LOG_RATE: u64 = 32 * 1024;
/// ...and at once.
pub const LOG_BURST: u64 = 256 * 1024;
/// How long a Chumby has to send its screen.
pub const SHOT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a Chumby has to answer a tap (after its hold) or a button.
pub const INPUT_ANSWER: Duration = Duration::from_secs(5);
/// How often the daemon looks for what's asked of a Chumby.
const TICK: Duration = Duration::from_millis(200);

fn invalid(what: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// The links up now, one a Chumby: a Chumby that connects again (it
/// restarted before the old connection was noticed gone) takes over, and
/// the old link ends.
#[derive(Default)]
pub struct Links {
    current: Mutex<HashMap<Name, u64>>,
    next: Mutex<u64>,
}

impl Links {
    fn begin(&self, name: &Name) -> u64 {
        let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
        *next += 1;
        self.current.lock().unwrap_or_else(|e| e.into_inner()).insert(name.clone(), *next);
        *next
    }

    fn current(&self, name: &Name, id: u64) -> bool {
        self.current.lock().unwrap_or_else(|e| e.into_inner()).get(name) == Some(&id)
    }
}

/// A Chumby's log on disk: at most `keep` lines, in two files.
pub struct LogStore {
    path: PathBuf,
    file: File,
    lines: usize,
    keep: usize,
}

fn log_path(state_dir: &Path, name: &Name) -> PathBuf {
    state_dir.join("logs").join(name)
}

fn old_path(path: &Path) -> PathBuf {
    path.with_extension("1")
}

impl LogStore {
    pub fn open(state_dir: &Path, name: &Name, keep: usize) -> io::Result<LogStore> {
        let path = log_path(state_dir, name);
        std::fs::create_dir_all(path.parent().expect("in logs/"))?;
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let lines = BufReader::new(File::open(&path)?).split(b'\n').count();
        let mut s = LogStore { path, file, lines, keep: keep.max(2) };
        if s.lines >= s.keep / 2 {
            s.rotate()?;
        }
        Ok(s)
    }

    /// Appends `line`, as neochumby_proto::dev::clean_line leaves it.
    pub fn append(&mut self, line: &str) -> io::Result<()> {
        let mut l = clean_line(line);
        l.push('\n');
        self.file.write_all(l.as_bytes())?;
        self.lines += 1;
        if self.lines >= self.keep / 2 {
            self.rotate()?;
        }
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        std::fs::rename(&self.path, old_path(&self.path))?;
        self.file = OpenOptions::new().create(true).append(true).open(&self.path)?;
        self.lines = 0;
        Ok(())
    }
}

/// A Chumby's log as kept, oldest first.
pub fn read_log(state_dir: &Path, name: &Name) -> io::Result<Vec<u8>> {
    let path = log_path(state_dir, name);
    let mut out = std::fs::read(old_path(&path)).unwrap_or_default();
    match File::open(&path) {
        Ok(mut f) => f.read_to_end(&mut out).map(|_| out),
        Err(e) if e.kind() == io::ErrorKind::NotFound && !out.is_empty() => Ok(out),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(io::Error::new(e.kind(), "no log yet")),
        Err(e) => Err(e),
    }
}

/// Prints a Chumby's log, then what's added to it, until `stop` says so;
/// across rotations.
pub fn follow(state_dir: &Path, name: &Name, out: &mut impl Write, stop: impl Fn() -> bool) -> io::Result<()> {
    let path = log_path(state_dir, name);
    let mut f: Option<File> = None;
    if let Ok(old) = std::fs::read(old_path(&path)) {
        out.write_all(&old)?;
    }
    loop {
        if f.is_none() {
            f = File::open(&path).ok();
        }
        if let Some(file) = f.as_mut() {
            io::copy(file, out)?;
            out.flush()?;
            // Rotated: what was written to the old file is read above; the
            // new one is read from its start.
            let ino = file.metadata()?.ino();
            if std::fs::metadata(&path).is_ok_and(|m| m.ino() != ino) {
                io::copy(file, out)?;
                f = None;
                continue;
            }
        }
        if stop() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Bytes a second, on average, with a burst: a token bucket.
pub struct RateLimit {
    rate: u64,
    burst: u64,
    tokens: u64,
    at: Instant,
    /// Lines refused since the last one let through.
    pub dropped: u64,
}

impl RateLimit {
    pub fn new(rate: u64, burst: u64) -> RateLimit {
        RateLimit { rate, burst, tokens: burst, at: Instant::now(), dropped: 0 }
    }

    /// Whether `n` more bytes may go now.
    pub fn admit(&mut self, n: u64, now: Instant) -> bool {
        let earned = now.saturating_duration_since(self.at).as_millis() as u64 * self.rate / 1000;
        if earned > 0 {
            self.tokens = (self.tokens + earned).min(self.burst);
            self.at = now;
        }
        if self.tokens >= n {
            self.tokens -= n;
            true
        } else {
            self.dropped += 1;
            false
        }
    }
}

fn requests(state_dir: &Path, name: &Name) -> PathBuf {
    state_dir.join("dev").join(name)
}

/// Whether `path` was there (and now isn't).
fn take(path: &Path) -> bool {
    std::fs::remove_file(path).is_ok()
}

/// Runs the developer link for paired Chumby `name` until either side
/// goes, the Chumby is no longer paired, or another link of its takes over.
pub fn run(api: &Api, name: &Name, mut s: Session) -> io::Result<()> {
    let id = api.links.begin(name);
    let mut log = LogStore::open(&api.state_dir, name, LOG_LINES)?;
    let asks = requests(&api.state_dir, name);
    std::fs::create_dir_all(&asks)?;
    let mut limit = RateLimit::new(LOG_RATE, LOG_BURST);
    // A screenshot asked for: when, and what has come of it.
    let mut shot: Option<(Instant, Option<ShotIn>)> = None;
    // A tap or button sent and not yet answered: by when it must be.
    let mut input: Option<Instant> = None;
    log.append(&format!("-- neochumbyd: {name} connected, protocol version {}", s.version()))?;

    while api.links.current(name, id) && api.state.paired(s.peer()).as_ref() == Some(name) {
        match s.recv_timeout(TICK)? {
            None => {}
            Some(Msg::Log(lines)) => {
                let now = Instant::now();
                for l in lines {
                    if !limit.admit(l.len().min(neochumby_proto::dev::MAX_LINE) as u64 + 1, now) {
                        continue;
                    }
                    if limit.dropped > 0 {
                        let n = std::mem::take(&mut limit.dropped);
                        log.append(&format!("-- neochumbyd: {n} lines dropped: more than {LOG_RATE} bytes a second"))?;
                    }
                    log.append(&l)?;
                }
            }
            Some(Msg::Screen(size)) => match shot.take() {
                Some((at, None)) => match size.map(|s| ShotIn::new(s).ok_or(s)) {
                    Some(Ok(screen)) => shot = Some((at, Some(screen))),
                    Some(Err(s)) => {
                        let why = format!("{name}'s screen is too big ({}x{})", s.width, s.height);
                        std::fs::write(asks.join("shot.err"), why)?;
                    }
                    None => {
                        let why = format!("{name} sent no screen; its log may say why");
                        std::fs::write(asks.join("shot.err"), why)?;
                    }
                },
                _ => return Err(invalid("a screen not asked for")),
            },
            Some(Msg::Data(d)) => {
                let Some((_, Some(screen))) = shot.as_mut() else {
                    return Err(invalid("data not asked for"));
                };
                screen.add(&d).map_err(invalid)?;
                if let Some(px) = screen.done() {
                    let tmp = asks.join("shot.png.new");
                    std::fs::write(&tmp, png::rgb565_le(screen.size.width.get(), screen.size.height.get(), px))?;
                    std::fs::rename(tmp, asks.join("shot.png"))?;
                    shot = None;
                }
            }
            Some(Msg::Done(r)) => {
                if input.take().is_none() {
                    return Err(invalid("an answer to nothing asked"));
                }
                match r {
                    Ok(()) => std::fs::write(asks.join("input.done"), "")?,
                    Err(why) => std::fs::write(asks.join("input.err"), format!("{name}: {}", clean_line(&why)))?,
                }
            }
            // A newer Chumby's, that this neochumbyd may ignore.
            Some(Msg::Unknown { .. }) => {}
            Some(m) => return Err(invalid(format!("unexpected {m:?}"))),
        }
        if shot.as_ref().is_some_and(|(at, _)| at.elapsed() > SHOT_TIMEOUT) {
            shot = None;
            std::fs::write(asks.join("shot.err"), format!("{name} didn't send its screen in time"))?;
        }
        if input.is_some_and(|by| Instant::now() > by) {
            input = None;
            std::fs::write(asks.join("input.err"), format!("{name} didn't answer (is its session this recent?)"))?;
        }
        if input.is_none()
            && let Ok(line) = std::fs::read_to_string(asks.join("input"))
        {
            let _ = std::fs::remove_file(asks.join("input"));
            let settings = api.state.settings(name);
            match parse_input(&line) {
                Err(e) => std::fs::write(asks.join("input.err"), e)?,
                Ok(_) if !settings.dev => std::fs::write(asks.join("input.err"), input_off(name))?,
                Ok(i) => {
                    log.append(&format!("-- neochumbyd: {}", input_line(i).trim()))?;
                    // What the Chumby goes by: its settings as they are now.
                    s.send(&version::config(settings))?;
                    s.send(&Msg::Input(i))?;
                    input = Some(Instant::now() + held(i) + INPUT_ANSWER);
                }
            }
        }
        if take(&asks.join("sync")) {
            log.append("-- neochumbyd: a sync round asked")?;
            s.send(&Msg::SyncNow)?;
        }
        if take(&asks.join("restart")) {
            log.append("-- neochumbyd: restart asked")?;
            s.send(&Msg::Restart)?;
        }
        if shot.is_none() && take(&asks.join("shot")) {
            s.send(&Msg::Shot)?;
            shot = Some((Instant::now(), None));
        }
    }
    Ok(())
}

/// Asks `name`'s session to restart, through the daemon: fails if the
/// daemon hasn't passed it on within `wait`, as when the Chumby isn't
/// connected.
pub fn restart(state_dir: &Path, name: &Name, wait: Duration) -> io::Result<()> {
    let asks = requests(state_dir, name);
    std::fs::create_dir_all(&asks)?;
    let ask = asks.join("restart");
    std::fs::write(&ask, "")?;
    let deadline = Instant::now() + wait;
    while ask.exists() {
        if Instant::now() > deadline {
            let _ = std::fs::remove_file(&ask);
            return Err(not_connected(name));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// How long `neochumbyd sync` waits for a round to begin, once asked and with
/// none running: the Chumby's receiver looks every second, unless its stick is
/// gone.
const SYNC_BEGINS: Duration = Duration::from_secs(180);
/// And for it to end, or for one running when it asked to: the longest a round
/// may take.
const SYNC_ENDS: Duration = Duration::from_secs(3600);

/// What a `neochumbyd sync` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Synced {
    /// The live set is the tree: how, in words.
    Done(String),
    /// Nothing can be written until the Chumby restarts into its live set.
    NeedsRestart(String),
}

/// Asks `name` for a sync round now, through the daemon, and waits for it to
/// end. Only a round that begins after this asks can answer: one already
/// running may have scanned an older tree, so this waits for it, and the
/// receiver, asked, starts the next as soon as it ends.
pub fn sync(state_dir: &Path, name: &Name, wait: Duration) -> io::Result<Synced> {
    sync_within(state_dir, name, wait, SYNC_BEGINS)
}

fn sync_within(state_dir: &Path, name: &Name, wait: Duration, begins: Duration) -> io::Result<Synced> {
    let asks = requests(state_dir, name);
    std::fs::create_dir_all(&asks)?;
    let (ask, begun, answer) = (asks.join("sync"), asks.join("sync.asked"), asks.join("sync.answer"));
    let _ = std::fs::remove_file(&answer);
    std::fs::write(&begun, "")?;
    std::fs::write(&ask, "")?;
    let give_up = |e: io::Error| {
        let _ = std::fs::remove_file(&ask);
        let _ = std::fs::remove_file(&begun);
        Err(e)
    };
    let deadline = Instant::now() + wait;
    while ask.exists() {
        if Instant::now() > deadline {
            return give_up(not_connected(name));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let running = asks.join(ROUND_RUNNING);
    let (mut deadline, most) = (Instant::now() + begins, Instant::now() + SYNC_ENDS);
    while begun.exists() {
        if running.exists() && Instant::now() < most {
            deadline = Instant::now() + begins;
        }
        if Instant::now() > deadline {
            return give_up(io::Error::other(format!("{name} didn't start a round: is its stick in?")));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let deadline = Instant::now() + SYNC_ENDS;
    loop {
        if let Ok(text) = std::fs::read_to_string(&answer) {
            let _ = std::fs::remove_file(&answer);
            return parse_answer(&text).map_err(io::Error::other);
        }
        if Instant::now() > deadline {
            return Err(io::Error::other(format!("{name}'s round didn't end in time")));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// While a round runs, in `dev/<name>`.
const ROUND_RUNNING: &str = "sync.round";

/// Says a round is running for `name`, until this is dropped.
pub struct RoundRuns(PathBuf);

impl Drop for RoundRuns {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A round starts for `name`. Not knowing is no reason to refuse it: a
/// `neochumbyd sync` just gives up on the wait sooner.
pub fn round_runs(state_dir: &Path, name: &Name) -> RoundRuns {
    let asks = requests(state_dir, name);
    let _ = std::fs::create_dir_all(&asks);
    let running = asks.join(ROUND_RUNNING);
    let _ = std::fs::write(&running, "");
    RoundRuns(running)
}

/// As neochumbyd starts, no round runs: what says so was left by one killed
/// during a round.
pub fn no_rounds_run(state_dir: &Path) {
    let Ok(chumbys) = std::fs::read_dir(state_dir.join("dev")) else { return };
    for c in chumbys.flatten() {
        let _ = std::fs::remove_file(c.path().join(ROUND_RUNNING));
    }
}

/// A round begins for `name`: whether `neochumbyd sync` waits on this one.
pub fn sync_started(state_dir: &Path, name: &Name) -> bool {
    take(&requests(state_dir, name).join("sync.asked"))
}

/// How a round ended, in dev/<name>/sync.answer: `ok`, `restart` or
/// `failed`, then the words for it.
fn answer_line(how: &Result<Synced, String>) -> String {
    let (word, what) = match how {
        Ok(Synced::Done(what)) => ("ok", what),
        Ok(Synced::NeedsRestart(why)) => ("restart", why),
        Err(why) => ("failed", why),
    };
    format!("{word} {}", clean_line(what))
}

/// What an [`answer_line`] says.
fn parse_answer(line: &str) -> Result<Synced, String> {
    match line.split_once(' ') {
        Some(("ok", what)) => Ok(Synced::Done(what.into())),
        Some(("restart", why)) => Ok(Synced::NeedsRestart(why.into())),
        Some(("failed", why)) => Err(why.into()),
        _ => Err(format!("not a round's answer: {}", clean_line(line))),
    }
}

/// Tells a waiting `neochumbyd sync` how its round ended.
pub fn sync_answer(state_dir: &Path, name: &Name, how: &Result<Synced, String>) {
    let asks = requests(state_dir, name);
    let tmp = asks.join("sync.answer.new");
    if std::fs::write(&tmp, answer_line(how)).is_ok() {
        let _ = std::fs::rename(tmp, asks.join("sync.answer"));
    }
}

/// Why a Chumby not set `dev=on` takes no input.
pub fn input_off(name: &Name) -> String {
    format!(
        "{name} takes no taps or button presses from here: its owner turns that on with `neochumbyd set {name} dev=on` (and off with `dev=`)"
    )
}

/// A tap or a button as the commands ask for it in dev/<name>/input:
/// `tap X Y HOLD_MS`, `button down`, `button up`.
pub fn input_line(i: Input) -> String {
    match i {
        Input::Tap { x, y, hold } => format!("tap {x} {y} {}\n", hold.ms()),
        Input::Button { down: true } => "button down\n".into(),
        Input::Button { down: false } => "button up\n".into(),
    }
}

/// What an [`input_line`] asks for.
pub fn parse_input(line: &str) -> Result<Input, String> {
    let w: Vec<&str> = line.split_whitespace().collect();
    let n = |s: &str| s.parse::<u16>().map_err(|_| format!("not a number: {}", clean_line(s)));
    match w[..] {
        ["tap", x, y, hold] => Ok(Input::Tap { x: n(x)?, y: n(y)?, hold: n(hold)?.try_into()? }),
        ["button", "down"] => Ok(Input::Button { down: true }),
        ["button", "up"] => Ok(Input::Button { down: false }),
        _ => Err(format!("not a tap or a button: {}", clean_line(line.trim()))),
    }
}

/// How long the Chumby is at it before it can answer.
fn held(i: Input) -> Duration {
    match i {
        Input::Tap { hold, .. } => Duration::from_millis(hold.ms().into()),
        Input::Button { .. } => Duration::ZERO,
    }
}

/// Asks `name` for a tap or a button (`i`) through the daemon, and waits
/// for the Chumby to say it's done. Fails if the daemon hasn't passed it on
/// within `wait`, the Chumby says why not, or it hasn't answered in time.
/// One at a time: fails if another is waiting.
pub fn input(state_dir: &Path, name: &Name, i: Input, wait: Duration) -> io::Result<()> {
    let asks = requests(state_dir, name);
    std::fs::create_dir_all(&asks)?;
    let (done, err, ask) = (asks.join("input.done"), asks.join("input.err"), asks.join("input"));
    let _ = std::fs::remove_file(&done);
    let _ = std::fs::remove_file(&err);
    // Written aside and linked into place, so the daemon never reads half
    // of it, and a request already waiting isn't replaced.
    let tmp = asks.join(format!("input.{}", std::process::id()));
    std::fs::write(&tmp, input_line(i))?;
    let linked = std::fs::hard_link(&tmp, &ask);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(io::Error::new(e.kind(), format!("another tap or button for {name} is waiting")));
        }
        r => r?,
    }
    let start = Instant::now();
    loop {
        if std::fs::remove_file(&done).is_ok() {
            return Ok(());
        }
        if let Ok(why) = std::fs::read_to_string(&err) {
            let _ = std::fs::remove_file(&err);
            return Err(io::Error::other(why));
        }
        if ask.exists() && start.elapsed() > wait {
            let _ = std::fs::remove_file(&ask);
            return Err(not_connected(name));
        }
        if start.elapsed() > wait + held(i) + INPUT_ANSWER + Duration::from_secs(1) {
            return Err(io::Error::new(io::ErrorKind::TimedOut, format!("no answer from {name}")));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn not_connected(name: &Name) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        format!("{name} isn't connected (is neochumbyd serving, and is {name}'s session running and this recent?)"),
    )
}

/// `name`'s screen, as a PNG at `out`, through the daemon: [`shot_png`].
pub fn shot(state_dir: &Path, name: &Name, out: &Path, wait: Duration) -> io::Result<()> {
    std::fs::write(out, shot_png(state_dir, name, wait)?)
}

/// `name`'s screen, as a PNG, through the daemon. Fails if the daemon
/// hasn't passed the request on within `wait`, or no screen has come
/// within `wait` and [`SHOT_TIMEOUT`].
pub fn shot_png(state_dir: &Path, name: &Name, wait: Duration) -> io::Result<Vec<u8>> {
    let asks = requests(state_dir, name);
    std::fs::create_dir_all(&asks)?;
    let (png, err) = (asks.join("shot.png"), asks.join("shot.err"));
    let _ = std::fs::remove_file(&png);
    let _ = std::fs::remove_file(&err);
    let ask = asks.join("shot");
    std::fs::write(&ask, "")?;
    let start = Instant::now();
    loop {
        if let Ok(bytes) = std::fs::read(&png) {
            let _ = std::fs::remove_file(&png);
            return Ok(bytes);
        }
        if let Ok(why) = std::fs::read_to_string(&err) {
            let _ = std::fs::remove_file(&err);
            return Err(io::Error::other(why));
        }
        if ask.exists() && start.elapsed() > wait {
            let _ = std::fs::remove_file(&ask);
            return Err(not_connected(name));
        }
        if start.elapsed() > wait + SHOT_TIMEOUT + Duration::from_secs(1) {
            return Err(io::Error::new(io::ErrorKind::TimedOut, format!("no screen from {name}")));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neochumby_proto::dev::MAX_HOLD_MS;
    use neochumby_proto::{ScreenSize, Settings};

    fn den() -> Name {
        "den".parse().unwrap()
    }

    fn tap(x: u16, y: u16, ms: u16) -> Input {
        Input::Tap { x, y, hold: ms.try_into().unwrap() }
    }

    fn dir(test: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("neochumbyd-dev-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn lines(b: &[u8]) -> Vec<String> {
        String::from_utf8_lossy(b).lines().map(str::to_string).collect()
    }

    #[test]
    fn the_log_is_bounded_and_rotated() {
        let d = dir("rotate");
        let mut log = LogStore::open(&d, &den(), 10).unwrap();
        for i in 0..23 {
            log.append(&format!("line {i}")).unwrap();
        }
        // Never more than 10 kept: the last 5 rotated out, and 3 since.
        let kept = lines(&read_log(&d, &den()).unwrap());
        assert_eq!(kept, (15..23).map(|i| format!("line {i}")).collect::<Vec<_>>());
        drop(log);

        // Opened again, it counts what's there.
        let mut log = LogStore::open(&d, &den(), 10).unwrap();
        log.append("again").unwrap();
        log.append("\x1b[2Jcleared?").unwrap();
        log.append(&"x".repeat(5000)).unwrap();
        let kept = lines(&read_log(&d, &den()).unwrap());
        assert_eq!(kept.len(), 6);
        assert_eq!(kept[4], "?[2Jcleared?");
        assert!(kept[5].len() <= neochumby_proto::dev::MAX_LINE);
        // Bytes on disk stay bounded, whatever is sent.
        for _ in 0..1000 {
            log.append(&"y".repeat(5000)).unwrap();
        }
        assert!(read_log(&d, &den()).unwrap().len() <= 10 * (neochumby_proto::dev::MAX_LINE + 1));

        assert!(read_log(&d, &"nobody".parse().unwrap()).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn following_survives_rotation() {
        let d = dir("follow");
        let mut log = LogStore::open(&d, &den(), 4).unwrap();
        log.append("a").unwrap();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let d2 = d.clone();
        let flag = done.clone();
        let t = std::thread::spawn(move || {
            let mut out = Vec::new();
            follow(&d2, &den(), &mut out, || flag.load(std::sync::atomic::Ordering::SeqCst)).unwrap();
            out
        });
        for l in ["b", "c", "d", "e"] {
            std::thread::sleep(Duration::from_millis(300));
            log.append(l).unwrap();
        }
        std::thread::sleep(Duration::from_millis(600));
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(lines(&t.join().unwrap()), ["a", "b", "c", "d", "e"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_rate_is_limited() {
        let mut r = RateLimit::new(1000, 3000);
        let t0 = Instant::now();
        assert!(r.admit(3000, t0));
        assert!(!r.admit(1, t0));
        assert!(!r.admit(1, t0));
        assert_eq!(r.dropped, 2);
        // Half a second earns 500 bytes.
        assert!(r.admit(500, t0 + Duration::from_millis(500)));
        assert!(!r.admit(10, t0 + Duration::from_millis(500)));
        // Never more than the burst saved up.
        assert!(!r.admit(3001, t0 + Duration::from_secs(100)));
        assert!(r.admit(3000, t0 + Duration::from_secs(100)));
    }

    #[test]
    fn asking_an_absent_chumby_fails_and_leaves_nothing() {
        let d = dir("absent");
        let e = restart(&d, &den(), Duration::from_millis(200)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotConnected);
        assert!(!d.join("dev/den/restart").exists());
        let e = shot(&d, &den(), &d.join("out.png"), Duration::from_millis(200)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotConnected);
        assert!(!d.join("dev/den/shot").exists());
        let e = input(&d, &den(), Input::Button { down: true }, Duration::from_millis(200)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotConnected);
        assert!(!d.join("dev/den/input").exists());
        // One at a time.
        std::fs::write(d.join("dev/den/input"), "button up\n").unwrap();
        let e = input(&d, &den(), Input::Button { down: true }, Duration::from_millis(200)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(d.join("dev/den/input")).unwrap(), "button up\n");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn input_requests_round_trip() {
        for i in [tap(0, 0, 0), tap(319, 239, MAX_HOLD_MS), Input::Button { down: true }, Input::Button { down: false }]
        {
            assert_eq!(parse_input(&input_line(i)), Ok(i));
        }
        for bad in ["", "tap 1 2", "tap 1 2 3 4", "tap -1 2 3", "tap 1 2 10001", "button", "button left", "shot"] {
            assert!(parse_input(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sync_answers_round_trip() {
        for how in [Ok(Synced::Done("a b".into())), Ok(Synced::NeedsRestart("c".into())), Err("d: e".to_string())] {
            assert_eq!(parse_answer(&answer_line(&how)), how);
        }
        for bad in ["", "ok", "done x"] {
            assert!(parse_answer(bad).unwrap_err().contains("not a round's answer"), "{bad}");
        }
    }

    /// A round running when `neochumbyd sync` asks can take longer than a
    /// round may take to begin; it is the next one that answers.
    #[test]
    fn sync_waits_out_a_round_already_running() {
        let d = dir("sync-running");
        let asks = requests(&d, &den());
        let begins = Duration::from_millis(200);
        let asked = |d: &Path| {
            let d = d.to_path_buf();
            std::thread::spawn(move || sync_within(&d, &den(), Duration::from_secs(5), begins))
        };
        let taken = || {
            while !asks.join("sync").exists() {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(take(&asks.join("sync")));
        };

        let running = round_runs(&d, &den());
        let waiting = asked(&d);
        taken();
        std::thread::sleep(begins * 4);
        assert!(!waiting.is_finished(), "gave up while a round was running");
        assert!(asks.join("sync.asked").exists(), "the round running doesn't answer");
        drop(running);
        assert!(sync_started(&d, &den()), "the next one does");
        sync_answer(&d, &den(), &Ok(Synced::Done("up to date".into())));
        assert_eq!(waiting.join().unwrap().unwrap(), Synced::Done("up to date".into()));

        // With none running, and none beginning: as before.
        let waiting = asked(&d);
        taken();
        let e = waiting.join().unwrap().unwrap_err();
        assert!(e.to_string().contains("didn't start a round"), "{e}");

        // One a killed neochumbyd left says nothing to the next.
        std::mem::forget(round_runs(&d, &den()));
        no_rounds_run(&d);
        assert!(!asks.join(ROUND_RUNNING).exists());
    }

    /// A fake Chumby on a real session with a real daemon: its log kept,
    /// and a restart and a screenshot asked of it by the commands.
    #[test]
    fn end_to_end() {
        use std::net::{TcpListener, TcpStream};
        use std::sync::Arc;

        use neochumby_proto::Identity;
        use neochumby_proto::dev::shot_chunks;

        use crate::state::State;

        let d = dir("e2e");
        let state = State::open(d.clone()).unwrap();
        let identity = state.identity().unwrap();
        let server_key = identity.public();
        let chumby = Identity::generate().unwrap();
        std::fs::write(d.join("paired").join(chumby.public().to_string()), "den\n").unwrap();
        let api = Api {
            state,
            identity,
            tree: d.join("tree"),
            state_dir: d.clone(),
            hashes: Default::default(),
            links: Links::default(),
            confine: crate::confine::Confine::Refused("not needed here".into()),
        };
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || crate::api::serve(l, Arc::new(api)));

        let mut s = Session::connect(TcpStream::connect(addr).unwrap(), &chumby, &server_key).unwrap();
        neochumby_proto::version::hello(&mut s, den(), Duration::from_secs(5)).unwrap();
        s.send(&Msg::Dev).unwrap();
        s.send(&Msg::Log(vec!["neochumby: opening home".into(), "\x1b[2Jboo".into()])).unwrap();
        let next = |s: &mut Session| loop {
            if let Some(m) = s.recv_timeout(Duration::from_millis(50)).unwrap() {
                return m;
            }
        };

        // Sync: the command waits for a round that began after it asked.
        let state_dir = d.clone();
        let asked = std::thread::spawn(move || sync(&state_dir, &den(), Duration::from_secs(5)));
        assert_eq!(next(&mut s), Msg::SyncNow);
        assert!(sync_started(&d, &den()), "the round that begins answers");
        assert!(!sync_started(&d, &den()), "and only that one");
        sync_answer(&d, &den(), &Ok(Synced::Done("up to date".into())));
        assert_eq!(asked.join().unwrap().unwrap(), Synced::Done("up to date".into()));
        let state_dir = d.clone();
        let asked = std::thread::spawn(move || sync(&state_dir, &den(), Duration::from_secs(5)));
        assert_eq!(next(&mut s), Msg::SyncNow);
        assert!(sync_started(&d, &den()));
        sync_answer(&d, &den(), &Ok(Synced::NeedsRestart("set a is running".into())));
        assert_eq!(asked.join().unwrap().unwrap(), Synced::NeedsRestart("set a is running".into()));

        // Restart: the command returns once the daemon has asked.
        let state_dir = d.clone();
        let asked = std::thread::spawn(move || restart(&state_dir, &den(), Duration::from_secs(5)));
        assert_eq!(next(&mut s), Msg::Restart);
        asked.join().unwrap().unwrap();

        // A screenshot: the Chumby sends its framebuffer in pieces.
        let (state_dir, out) = (d.clone(), d.join("den.png"));
        let asked = std::thread::spawn(move || shot(&state_dir, &den(), &out, Duration::from_secs(5)));
        assert_eq!(next(&mut s), Msg::Shot);
        let px: Vec<u8> = [0xf800u16, 0x001f].repeat(320 * 120).iter().flat_map(|p| p.to_le_bytes()).collect();
        s.send(&Msg::Screen(ScreenSize::new(320, 240))).unwrap();
        for (i, c) in shot_chunks(&px).enumerate() {
            s.send(&Msg::Data(c.to_vec())).unwrap();
            if i == 1 {
                // Log lines may come between the pieces.
                s.send(&Msg::Log(vec!["mid-shot".into()])).unwrap();
            }
        }
        asked.join().unwrap().unwrap();
        let (w, h, raw) = png::tests::read(&std::fs::read(d.join("den.png")).unwrap());
        assert_eq!((w, h), (320, 240));
        assert_eq!(&raw[..6], [255, 0, 0, 0, 0, 255]);

        // Input, without dev=on: refused, and nothing reaches the Chumby.
        let ask = |i: Input| {
            let state_dir = d.clone();
            std::thread::spawn(move || input(&state_dir, &den(), i, Duration::from_secs(5)))
        };
        let e = ask(tap(10, 20, 0)).join().unwrap().unwrap_err();
        assert_eq!(e.to_string(), input_off(&den()));
        let e = ask(Input::Button { down: true }).join().unwrap().unwrap_err();
        assert_eq!(e.to_string(), input_off(&den()));
        assert_eq!(s.recv_timeout(Duration::from_millis(300)).unwrap(), None);

        // With it: the settings again, then the tap, answered once done.
        State::open(d.clone()).unwrap().set(&den(), "dev", "on").unwrap();
        let asked = ask(tap(10, 20, 100));
        let mut on = Settings::default();
        on.dev = true;
        let settings = |m: Msg| match m {
            Msg::Config(c) => c.settings,
            m => panic!("not its settings: {m:?}"),
        };
        assert_eq!(settings(next(&mut s)), on);
        assert_eq!(next(&mut s), Msg::Input(tap(10, 20, 100)));
        assert!(!asked.is_finished());
        s.send(&Msg::Done(Ok(()))).unwrap();
        asked.join().unwrap().unwrap();
        // The button, and why it couldn't be pressed.
        let asked = ask(Input::Button { down: true });
        assert_eq!(settings(next(&mut s)), on);
        assert_eq!(next(&mut s), Msg::Input(Input::Button { down: true }));
        s.send(&Msg::Done(Err("game has the button\x1b[2J".into()))).unwrap();
        assert_eq!(asked.join().unwrap().unwrap_err().to_string(), "den: game has the button?[2J");
        // Turned off again: refused once more.
        State::open(d.clone()).unwrap().set(&den(), "dev", "").unwrap();
        let e = ask(Input::Button { down: false }).join().unwrap().unwrap_err();
        assert_eq!(e.to_string(), input_off(&den()));
        assert_eq!(s.recv_timeout(Duration::from_millis(300)).unwrap(), None);

        // What it logged, cleaned, after the daemon's own line.
        let kept = lines(&read_log(&d, &den()).unwrap());
        assert_eq!(
            kept,
            [
                "-- neochumbyd: den connected, protocol version 3",
                "neochumby: opening home",
                "?[2Jboo",
                "-- neochumbyd: a sync round asked",
                "-- neochumbyd: a sync round asked",
                "-- neochumbyd: restart asked",
                "mid-shot",
                "-- neochumbyd: tap 10 20 100",
                "-- neochumbyd: button down",
            ]
        );

        // A screen nobody asked for ends the link.
        s.send(&Msg::Data(vec![0; 10])).unwrap();
        let gone = (0..100).any(|_| s.recv_timeout(Duration::from_millis(50)).is_err());
        assert!(gone, "the link should have ended");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
