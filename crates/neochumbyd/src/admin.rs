//! The admin protocol: how the command line's catalog commands (`install`,
//! `uninstall`, `catalog auto-update`) and its answers to a Chumby's GET APPS
//! requests act, with the owner's token, over a connected pair of its own
//! ([`local`]). Nothing outside this process can reach it: no socket has a
//! path, and no app is given one.
//!
//! The protocol is lines of text. A request is a command and its words,
//! separated by spaces, ending in a newline, at most 1024 bytes. The answer
//! is any number of lines of data, then one line that is `ok`, perhaps with
//! a word, or `error` and a message. A connection takes any number of
//! requests, one after another. No value holds a space: names, codes, keys,
//! addresses and settings are all single words.
//!
//!   paired                    paired NAME KEY [K=V ...]   each Chumby
//!                             ok                          paired, and its
//!                                                         settings
//!   forget NAME TOKEN         ok          revokes NAME
//!   set NAME KEY=VALUE TOKEN  ok          one of a Chumby's settings;
//!                                         KEY= removes it
//!   check TOKEN               ok          whether TOKEN is the owner's,
//!                                         for the page's own login
//!   requests                  request CODE CHUMBY WHAT...
//!                             ok          each Chumby's GET APPS asking
//!                                         to install or remove an app
//!   approve CODE TOKEN        summary ... a request's CODE (ABCD-EF23)
//!   refuse CODE TOKEN         ok CHUMBY   approves or refuses it
//!   install SPEC ASKS TOKEN   summary ... installs or updates the catalog
//!                             ok APP      app SPEC (crate:NAME@VERSION),
//!                                         checked as `neochumbyd install`
//!                                         does, if it asks for exactly
//!                                         ASKS: its access words and its
//!                                         companion's hosts, joined by
//!                                         commas (`none`); the summary's
//!                                         lines, then its directory
//!   uninstall APP TOKEN       ok          removes a catalog app
//!   auto-update               ok on|off   whether a catalog app updates
//!                                         by itself to a version asking
//!                                         for nothing new
//!   auto-update on|off TOKEN  ok
//!
//! TOKEN is the owner's (`neochumbyd token`). Every change needs it; only
//! reading (`paired`, `requests`, `auto-update`) and `check` don't. A wrong
//! token is answered after a second, to slow guessing.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use neochumby_proto::Name;

use crate::catalog::chumby::parse_code;
use crate::state::State;

/// The longest request line.
const MAX_LINE: usize = 1024;

/// A request, understood. Its words are checked no further than a type here
/// says: a code's request, a setting and a spec are each checked by what
/// acts on them.
enum Command<'a> {
    Paired,
    Requests,
    AutoUpdates,
    /// Whether the token that comes with it is the owner's.
    Check,
    Decide {
        code: &'a str,
        yes: bool,
    },
    Forget(Name),
    Set {
        name: Name,
        key: &'a str,
        value: &'a str,
    },
    Install {
        spec: &'a str,
        asks: &'a str,
    },
    Uninstall {
        app: &'a str,
    },
    SetAutoUpdates(bool),
}

/// Why a request wasn't done.
#[derive(Debug)]
enum Refusal {
    /// Its token isn't the owner's: answered slowly.
    WrongToken,
    Other(String),
}

impl From<String> for Refusal {
    fn from(e: String) -> Refusal {
        Refusal::Other(e)
    }
}

impl From<io::Error> for Refusal {
    fn from(e: io::Error) -> Refusal {
        Refusal::Other(e.to_string())
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Refusal::WrongToken => f.write_str("wrong token"),
            Refusal::Other(e) => f.write_str(&e.replace('\n', " ")),
        }
    }
}

/// Every command's name, to tell one given wrong words from one there
/// isn't.
const COMMANDS: &[&str] =
    &["paired", "requests", "check", "approve", "refuse", "forget", "set", "install", "uninstall", "auto-update"];

impl<'a> Command<'a> {
    /// The command in `line`, and the token it comes with: every command
    /// but the three that only read has one.
    fn parse(line: &'a str) -> Result<(Command<'a>, Option<&'a str>), String> {
        let words: Vec<&str> = line.split(' ').collect();
        let named = |n: &str| n.parse::<Name>().map_err(|e| format!("{n}: {e}"));
        Ok(match words[..] {
            ["paired"] => (Command::Paired, None),
            ["requests"] => (Command::Requests, None),
            ["auto-update"] => (Command::AutoUpdates, None),
            ["check", token] => (Command::Check, Some(token)),
            [cmd @ ("approve" | "refuse"), code, token] if parse_code(code).is_some() => {
                (Command::Decide { code, yes: cmd == "approve" }, Some(token))
            }
            ["approve" | "refuse", _, _] => return Err("not a request's code".into()),
            ["forget", name, token] => (Command::Forget(named(name)?), Some(token)),
            ["set", name, setting, token] => {
                let (key, value) = setting.split_once('=').ok_or("set NAME KEY=VALUE TOKEN")?;
                (Command::Set { name: named(name)?, key, value }, Some(token))
            }
            ["install", spec, asks, token] => (Command::Install { spec, asks }, Some(token)),
            ["uninstall", app, token] => (Command::Uninstall { app }, Some(token)),
            ["auto-update", "on", token] => (Command::SetAutoUpdates(true), Some(token)),
            ["auto-update", "off", token] => (Command::SetAutoUpdates(false), Some(token)),
            ["auto-update", _, _] => return Err("auto-update [on|off TOKEN]".into()),
            [cmd, ..] if COMMANDS.contains(&cmd) => return Err(format!("{cmd}: wrong number of words")),
            _ => return Err("unknown command".into()),
        })
    }
}

/// Sends `line` as the command line, over a connected pair whose other end
/// this process answers: the answer's data lines and the word after `ok`
/// (if any), or the error. The owner's token, if the request needs it, is
/// in `line`, as from anyone else.
pub fn local(state: &State, line: &str) -> Result<Vec<String>, String> {
    let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
    let st = state.clone();
    let server = std::thread::spawn(move || answer_on(&st, theirs));
    let mut w = ours.try_clone().map_err(|e| e.to_string())?;
    w.write_all(format!("{line}\n").as_bytes()).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for l in BufReader::new(ours).lines() {
        let l = l.map_err(|e| e.to_string())?;
        if let Some(e) = l.strip_prefix("error ") {
            return Err(e.to_string());
        }
        if l == "ok" || l.starts_with("ok ") {
            if let Some(word) = l.strip_prefix("ok ") {
                out.push(word.to_string());
            }
            // Closed, so that its answering ends.
            let _ = w.shutdown(std::net::Shutdown::Both);
            let _ = server.join();
            return Ok(out);
        }
        out.push(l);
    }
    Err("the admin protocol closed without an answer".into())
}

/// Answers requests on `conn` until it closes.
fn answer_on(state: &State, conn: UnixStream) -> io::Result<()> {
    let mut out = conn.try_clone()?;
    let mut r = BufReader::new(conn);
    loop {
        let mut line = String::new();
        let n = (&mut r).take(MAX_LINE as u64 + 1).read_line(&mut line)?;
        if n == 0 {
            return Ok(());
        }
        if !line.ends_with('\n') {
            out.write_all(b"error line too long\n")?;
            return Ok(());
        }
        let answer = answer(state, line.trim_end_matches(['\n', '\r']));
        if matches!(answer, Err(Refusal::WrongToken)) {
            std::thread::sleep(Duration::from_secs(1));
        }
        out.write_all(text(answer).as_bytes())?;
    }
}

/// An answer as it is sent, every line of it.
fn text(answer: Result<String, Refusal>) -> String {
    answer.unwrap_or_else(|e| format!("error {e}\n"))
}

/// The answer to one request, as it is sent.
#[cfg(test)]
pub fn request(state: &State, line: &str) -> String {
    text(answer(state, line))
}

fn answer(state: &State, line: &str) -> Result<String, Refusal> {
    let (command, token) = Command::parse(line)?;
    if token.is_some_and(|t| !state.is_owner_token(t)) {
        eprintln!("neochumbyd: admin: {}: wrong token", line.split(' ').next().unwrap_or_default());
        return Err(Refusal::WrongToken);
    }
    let ok = || Ok("ok\n".to_string());
    match command {
        Command::Check => ok(),
        Command::Paired => {
            let mut out = String::new();
            for (name, key) in state.pairs()? {
                let settings: String = state.settings(&name).to_string().lines().map(|l| format!(" {l}")).collect();
                out.push_str(&format!("paired {name} {key}{settings}\n"));
            }
            Ok(out + "ok\n")
        }
        Command::Requests => {
            let mut out = String::new();
            for r in crate::catalog::chumby::requests(state.dir()) {
                out.push_str(&format!("request {} {} {}\n", r.code, r.chumby, r.what.replace('\n', " ")));
            }
            Ok(out + "ok\n")
        }
        Command::AutoUpdates => {
            Ok(format!("ok {}\n", if crate::catalog::auto_updates(state.dir()) { "on" } else { "off" }))
        }
        Command::Decide { code, yes } => {
            let r = crate::catalog::chumby::decide(state.dir(), code, yes)?;
            eprintln!(
                "neochumbyd: admin: {} {}: {} asked to {}",
                if yes { "approved" } else { "refused" },
                r.code,
                r.chumby,
                r.what
            );
            let summary: String = r.summary.lines().map(|l| format!("summary {}\n", l.trim_start())).collect();
            Ok(format!("{summary}ok {}\n", r.chumby))
        }
        Command::Forget(name) => {
            state.forget(&name)?;
            eprintln!("neochumbyd: admin: forgot {name}");
            ok()
        }
        Command::Install { spec, asks } => {
            let lines = crate::catalog::admin_install(state.dir(), spec, asks)?;
            let (app, summary) = lines.split_last().ok_or_else(|| "nothing installed".to_string())?;
            let summary: String = summary.iter().map(|l| format!("{l}\n")).collect();
            Ok(format!("{summary}ok {app}\n"))
        }
        Command::Uninstall { app } => {
            crate::catalog::admin_uninstall(state.dir(), app)?;
            ok()
        }
        Command::SetAutoUpdates(on) => {
            crate::catalog::set_auto_updates(state.dir(), on)?;
            ok()
        }
        Command::Set { name, key, value } => {
            state.set(&name, key, value)?;
            eprintln!("neochumbyd: admin: {name}: {key}={value}");
            ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neochumby_proto::Identity;

    use neochumby_proto::settings::key::{DEV, START};

    fn temp_state(what: &str) -> (std::path::PathBuf, State) {
        let dir = std::env::temp_dir().join(format!("neochumbyd-admin-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (dir.clone(), State::open(dir).unwrap())
    }

    #[test]
    fn requests() {
        let (dir, st) = temp_state("requests");
        let token = st.owner_token().unwrap();
        let key = Identity::generate().unwrap().public();
        st.add(&"kitchen".parse().unwrap(), &key, false).unwrap();
        assert_eq!(request(&st, "check nope"), "error wrong token\n");
        assert_eq!(request(&st, &format!("check {token}")), "ok\n");
        // A code for pairing means nothing now, with the token or without.
        let pairing = "0100-0000-0000-0000-0000-0000-0000-0000";
        for cmd in ["approve", "refuse"] {
            assert_eq!(request(&st, &format!("{cmd} {pairing} {token}")), "error not a request's code\n");
        }
        assert_eq!(request(&st, "pending"), "error unknown command\n");
        assert_eq!(request(&st, &format!("replace {pairing} {token}")), "error unknown command\n");

        // Every change needs the token.
        assert_eq!(request(&st, &format!("set kitchen {START}=wx")), "error set: wrong number of words\n");
        assert_eq!(request(&st, &format!("set kitchen {START}=wx nope")), "error wrong token\n");
        assert_eq!(request(&st, &format!("set kitchen {DEV}=on nope")), "error wrong token\n");
        assert_eq!(request(&st, "paired"), format!("paired kitchen {}\nok\n", key));
        assert_eq!(request(&st, &format!("set kitchen {START}=wx {token}")), "ok\n");
        assert_eq!(request(&st, "paired"), format!("paired kitchen {} {START}=wx\nok\n", key));
        assert!(
            request(&st, &format!("set kitchen {START}=No.App {token}"))
                .starts_with(&format!("error {START} names an app"))
        );
        assert_eq!(request(&st, &format!("set kitchen {START} {token}")), "error set NAME KEY=VALUE TOKEN\n");
        assert!(request(&st, &format!("set kitchen {START}=a!b {token}")).starts_with("error"));
        assert!(request(&st, &format!("set lounge {START}=wx {token}")).starts_with("error no Chumby"));
        assert!(request(&st, &format!("forget Kitchen! {token}")).starts_with("error Kitchen!: a name is"));

        assert_eq!(request(&st, "forget kitchen"), "error forget: wrong number of words\n");
        assert_eq!(request(&st, "forget kitchen nope"), "error wrong token\n");
        assert!(request(&st, "paired").starts_with("paired kitchen "), "still paired");
        assert_eq!(request(&st, &format!("forget kitchen {token}")), "ok\n");
        assert_eq!(request(&st, "paired"), "ok\n");
        assert_eq!(request(&st, "paired x"), "error paired: wrong number of words\n");
        assert_eq!(request(&st, ""), "error unknown command\n");
        assert_eq!(request(&st, "rm -rf /"), "error unknown command\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Over the connected pair the command line uses.
    #[test]
    fn locally() {
        let (dir, st) = temp_state("local");
        let token = st.owner_token().unwrap();
        assert_eq!(local(&st, "paired").unwrap(), Vec::<String>::new());
        assert_eq!(local(&st, &format!("check {token}")).unwrap(), Vec::<String>::new());
        assert_eq!(local(&st, "frobnicate").unwrap_err(), "unknown command");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
