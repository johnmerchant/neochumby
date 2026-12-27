//! A Chumby's settings, as its owner sets them on its neochumbyd
//! (`neochumbyd set NAME KEY=VALUE`), as [`Msg::Config`](crate::Msg::Config)
//! carries them, and as both ends keep them in files (`key=value` lines):
//! [`Settings`] in code, and pairs only on the way in and out.
//!
//! The keys the session acts on have typed fields, and a value that isn't
//! one of theirs is refused. Any other key is an app's own, kept as a pair
//! in [`Settings::other`] and sent on as it came.

use std::fmt;

use crate::{MAX_NAME, Name};

/// The keys with fields of their own.
pub mod key {
    /// The app the session opens first.
    pub const START: &str = "start";
    /// The default player (an app whose manifest says `player = true`).
    pub const PLAYER: &str = "player";
    /// The app whose transition plays between apps (one whose manifest
    /// names a `transition`).
    pub const TRANSITION: &str = "transition";
    /// Taps and button presses from neochumbyd (crate::dev): `on` or `off`.
    pub const DEV: &str = "dev";
    /// The apps the owner trusts, separated by `:`.
    pub const TRUSTED: &str = "trusted";
    /// `frontend_<app>=<frontend>`: the owner approves an app as `<app>`'s
    /// frontend ([`Settings::frontend`](super::Settings::frontend)).
    pub const FRONTEND: &str = "frontend_";
}

/// `dev=`'s values.
const ON: &str = "on";
const OFF: &str = "off";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Settings {
    /// `start`: the app the session opens first, if set. Trusted only as
    /// far as the tree goes: the session checks the app is there.
    pub start: Option<Name>,
    /// `player`: the default player, if set; checked like `start`.
    pub player: Option<Name>,
    /// `transition`: the app animating switches between apps, if set;
    /// checked like `start`.
    pub transition: Option<Name>,
    /// `dev=on`: the Chumby takes taps and button presses from its
    /// neochumbyd. Off unless set (crate::dev).
    pub dev: bool,
    /// `trusted`: the apps the owner trusts (a catalog app, on a kernel
    /// that can't confine it, runs only if it is one).
    pub trusted: Vec<Name>,
    /// `frontend_<app>`: the approved frontends, by their whole key.
    frontends: Vec<(String, Name)>,
    /// Every other pair, in the order it was set: [`valid`], and no key
    /// twice.
    other: Vec<(String, String)>,
}

impl Settings {
    /// From the wire's pairs: Err with why at the first that isn't
    /// [`valid`], isn't one of its key's values, or is a key given twice.
    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Result<Settings, String> {
        let mut s = Settings::default();
        let mut seen: Vec<String> = Vec::new();
        for (k, v) in pairs {
            if seen.contains(&k) {
                return Err(format!("{k} is set twice"));
            }
            s.set(&k, &v)?;
            seen.push(k);
        }
        Ok(s)
    }

    /// From a file's `key=value` lines, as [`fmt::Display`] writes them,
    /// with what was wrong with each line left out: one bad line (a file
    /// edited by hand) doesn't lose the rest.
    pub fn parse(text: &str) -> (Settings, Vec<String>) {
        let mut s = Settings::default();
        let mut wrong = Vec::new();
        for l in text.lines().filter(|l| !l.is_empty()) {
            let set = l.split_once('=').ok_or_else(|| "not key=value".to_string()).and_then(|(k, v)| match s.get(k) {
                Some(_) => Err("set twice".into()),
                None => s.set(k, v),
            });
            if let Err(e) = set {
                wrong.push(format!("{l:?}: {e}"));
            }
        }
        (s, wrong)
    }

    /// The pairs for the wire: the typed fields that are set (`dev` only
    /// when on), then the rest.
    pub fn to_pairs(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut put = |k: &str, v: &str| out.push((k.to_string(), v.to_string()));
        for (k, v) in [(key::START, &self.start), (key::PLAYER, &self.player), (key::TRANSITION, &self.transition)] {
            if let Some(v) = v {
                put(k, v);
            }
        }
        if self.dev {
            put(key::DEV, ON);
        }
        if !self.trusted.is_empty() {
            put(key::TRUSTED, &self.trusted.join(":"));
        }
        for (k, v) in &self.frontends {
            put(k, v);
        }
        out.extend(self.other.iter().cloned());
        out
    }

    /// The value of `key`, if it is set.
    pub fn get(&self, key: &str) -> Option<String> {
        self.to_pairs().into_iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Sets `key`, in place of what it was. Err, with why, for a pair that
    /// isn't [`valid`], or a value that isn't one of its key's.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        check_key(key)?;
        if !valid(key, value) {
            return Err("bad setting: values are 1-128 of A-Z a-z 0-9 . : / _ -".into());
        }
        let app =
            |v: &str| v.parse::<Name>().map_err(|_| format!("{key} names an app: 1-{MAX_NAME} of a-z, 0-9, _ and -"));
        match key {
            key::START => self.start = Some(app(value)?),
            key::PLAYER => self.player = Some(app(value)?),
            key::TRANSITION => self.transition = Some(app(value)?),
            key::DEV => {
                self.dev = match value {
                    ON => true,
                    OFF => false,
                    _ => return Err(format!("{key} is {ON} or {OFF}")),
                }
            }
            key::TRUSTED => self.trusted = value.split(':').map(app).collect::<Result<_, _>>()?,
            _ if key.starts_with(key::FRONTEND) => {
                let v = app(value)?;
                self.frontends.retain(|(k, _)| k != key);
                self.frontends.push((key.to_string(), v));
            }
            _ => {
                self.other.retain(|(k, _)| k != key);
                self.other.push((key.to_string(), value.to_string()));
            }
        }
        Ok(())
    }

    /// Removes `key`, if it is set.
    pub fn unset(&mut self, key: &str) -> Result<(), String> {
        check_key(key)?;
        match key {
            key::START => self.start = None,
            key::PLAYER => self.player = None,
            key::TRANSITION => self.transition = None,
            key::DEV => self.dev = false,
            key::TRUSTED => self.trusted.clear(),
            _ => {
                self.frontends.retain(|(k, _)| k != key);
                self.other.retain(|(k, _)| k != key);
            }
        }
        Ok(())
    }

    /// The frontend approved for `app`, if one is.
    pub fn frontend(&self, app: &str) -> Option<&Name> {
        let key = frontend(app);
        self.frontends.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }
}

/// A file's lines, one a pair ([`Settings::parse`]).
impl fmt::Display for Settings {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.to_pairs().iter().try_for_each(|(k, v)| writeln!(f, "{k}={v}"))
    }
}

/// The key that approves a frontend for `app` (`frontend_airplay`): `app`
/// with `-` written `_`, as keys have no `-`. The frontend's own manifest
/// names the app exactly (`frontend = "airplay"`).
pub fn frontend(app: &str) -> String {
    format!("{}{}", key::FRONTEND, app.replace('-', "_"))
}

fn check_key(key: &str) -> Result<(), String> {
    match valid(key, "x") {
        true => Ok(()),
        false => Err("bad setting: keys are 1-32 of a-z and _".into()),
    }
}

/// A pair a Chumby keeps: a short lower-case key, and a value of the
/// characters its conf files accept.
pub fn valid(key: &str, value: &str) -> bool {
    (1..=32).contains(&key.len())
        && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        && (1..=128).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b".:/_-".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(p: &[(&str, &str)]) -> Vec<(String, String)> {
        p.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn from(p: &[(&str, &str)]) -> Result<Settings, String> {
        Settings::from_pairs(pairs(p))
    }

    #[test]
    fn typed_fields_and_the_rest() {
        let all = [
            ("start", "wx"),
            ("player", "somafm"),
            ("transition", "transitions"),
            ("dev", "on"),
            ("trusted", "clock:weather"),
            ("frontend_my_radio", "nowplaying"),
            ("theme", "dark"),
        ];
        let mut back = all;
        back.reverse();
        let s = from(&back).unwrap();
        assert_eq!(s.start.as_deref(), Some("wx"));
        assert_eq!(s.player.as_deref(), Some("somafm"));
        assert_eq!(s.transition.as_deref(), Some("transitions"));
        assert!(s.dev);
        assert_eq!(s.trusted, ["clock", "weather"]);
        assert_eq!(s.frontend("my-radio").map(Name::as_str), Some("nowplaying"));
        assert_eq!(s.frontend("airplay"), None);
        assert_eq!(s.get("theme").as_deref(), Some("dark"));
        assert_eq!(s.to_pairs(), pairs(&all));
        assert_eq!(Settings::from_pairs(s.to_pairs()).unwrap(), s);
        assert_eq!(Settings::parse(&s.to_string()), (s, vec![]));
        // dev=off is the default, so it needs no pair.
        assert_eq!(from(&[("dev", "off")]).unwrap(), Settings::default());
    }

    #[test]
    fn what_isnt_a_setting_is_refused() {
        for (k, v) in [
            ("start", "Wx"),
            ("player", "../x"),
            ("transition", "a.b"),
            ("dev", "On"),
            ("dev", "yes"),
            ("trusted", "clock:"),
            ("trusted", "clock:We"),
            ("frontend_airplay", "Now:Playing"),
            ("Home", "wx"),
            ("theme", "a\nb=c"),
            ("theme", ""),
            ("proto.version", "2"),
            ("", "x"),
        ] {
            assert!(from(&[(k, v)]).is_err(), "{k}={v}");
        }
        assert!(from(&[("theme", "a"), ("theme", "b")]).unwrap_err().contains("twice"));
        assert!(from(&[("dev", "off"), ("dev", "on")]).unwrap_err().contains("twice"));
    }

    #[test]
    fn set_and_unset() {
        let mut s = Settings::default();
        for (k, v) in [("theme", "dark"), ("start", "home"), ("theme", "light"), ("dev", "on")] {
            s.set(k, v).unwrap();
        }
        assert_eq!(s.to_string(), "start=home\ndev=on\ntheme=light\n");
        let before = s.clone();
        assert!(s.set("start", "No.App").is_err());
        assert_eq!(s, before, "refused, and nothing changed");
        for k in ["start", "dev", "theme", "frontend_x", "never_set"] {
            s.unset(k).unwrap();
        }
        assert_eq!(s, Settings::default());
        assert!(s.unset("Home").is_err());
    }

    #[test]
    fn a_bad_line_in_a_file_loses_only_itself() {
        let (s, wrong) = Settings::parse("start=wx\ngarbage\ndev=maybe\nstart=home\ntheme=dark\n");
        assert_eq!(s.to_string(), "start=wx\ntheme=dark\n");
        assert_eq!(wrong.len(), 3, "{wrong:?}");
    }
}
