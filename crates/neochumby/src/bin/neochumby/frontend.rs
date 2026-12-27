//! Frontends: an app that shows another app, in its place, through that
//! app's service (neochumby::service). Its manifest names the app it's for
//! (`frontend=airplay`), and the owner approves it with the Chumby's
//! settings (`frontend_airplay=<frontend>`, from neochumbyd or else
//! the stick's neochumby.conf), read as the session starts. Once approved:
//!
//! - **it's opened in the app's place**, however the app is opened (from
//!   an app list, a MUSIC button for a player, or the app's own service);
//! - **it reaches the app's service:** the service is told the frontend's
//!   uid (NEOCHUMBY_CLIENTS) and takes it, and the frontend which app it's
//!   for (NEOCHUMBY_FRONTEND).
//!
//! The services' sockets are the session's too: it binds each app's
//! (neochumby::service::bind) as it starts, before it runs any app, and
//! hands it to that app's service each time it starts it
//! (NEOCHUMBY_LISTENER), so no app can take another's name first. A
//! frontend, or an app's exec, takes only a socket the session made.
//!
//! A frontend built as WebAssembly (`wasm=`) is approved, opened and let in
//! the same way: its exec is the wasm runner, under the frontend's own uid,
//! which makes the connection for it.
//!
//! An app has at most one approved frontend. One that isn't here, has no
//! exec, can't run here, or whose manifest names another app, is refused,
//! with the reason logged, and the app opens as itself.

use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixListener;
use std::sync::OnceLock;

use neochumby::apps::App;
use neochumby::service;
use neochumby_proto::Name;

use crate::jail;

/// The approvals, as (app, frontend): set once as the session starts.
static APPROVED: OnceLock<Vec<Approval>> = OnceLock::new();
/// The services' sockets, by app: bound once as the session starts.
static LISTENERS: OnceLock<Vec<(Name, UnixListener)>> = OnceLock::new();

/// `frontend`, if it may be `app`'s frontend here; else why not.
pub fn eligible<'a>(apps: &'a [App], app: &str, frontend: &str) -> Result<&'a App, &'static str> {
    let f = apps.iter().find(|a| a.name == frontend).ok_or("no such app here")?;
    if f.frontend.as_deref() != Some(app) {
        Err("its manifest doesn't say it's this app's frontend")
    } else if f.exec.is_none() {
        Err("it has no exec")
    } else if !f.runnable() {
        Err("it needs a paired neochumbyd")
    } else if !apps.iter().any(|a| a.name == app) {
        Err("the app it's for isn't here")
    } else {
        Ok(f)
    }
}

/// The approvals among `apps`, from `setting` (the frontend approved for
/// an app, and where that came from): each app that a frontend names, whose
/// setting names that frontend and which may be it.
pub fn resolve(apps: &[App], setting: impl Fn(&Name) -> Option<(&'static str, Name)>) -> Vec<(Name, Name)> {
    let mut wanted: Vec<&Name> = apps.iter().filter_map(|a| a.frontend.as_ref()).collect();
    wanted.sort_unstable();
    wanted.dedup();
    let mut out = Vec::new();
    for app in wanted {
        let key = neochumby_proto::settings::frontend(app);
        let Some((from, name)) = setting(app) else { continue };
        match eligible(apps, app, &name) {
            Ok(f) => {
                eprintln!("neochumby: {name} is {app}'s frontend ({key}, {from})");
                out.push((app.clone(), f.name.clone()));
            }
            Err(why) => eprintln!("neochumby: {key}={name} ({from}) can't be: {why}"),
        }
    }
    out
}

/// One approval, with the frontend's uid while jails are on
/// (jail::uid_of).
struct Approval {
    app: Name,
    frontend: Name,
    frontend_uid: Option<u32>,
}

/// Keeps the approvals for the session's run. After jail::init, for the
/// uids.
pub fn init(apps: &[App], approved: Vec<(Name, Name)>) {
    let all = approved
        .into_iter()
        .map(|(app, frontend)| Approval { frontend_uid: jail::uid_of(apps, &frontend), app, frontend })
        .collect();
    let _ = APPROVED.set(all);
}

fn approved() -> &'static [Approval] {
    APPROVED.get().map(Vec::as_slice).unwrap_or_default()
}

/// The frontend opened in `app`'s place, if one is approved.
pub fn instead_of(app: &str) -> Option<&'static str> {
    approved().iter().find(|a| a.app == app).map(|a| a.frontend.as_str())
}

/// What the session tells `app`'s exec and service, and an approved
/// frontend's, beside the rest (child.rs): the uids that may connect to
/// it (neochumby::service::CLIENTS_ENV), and the app it's a frontend for
/// (FRONTEND_ENV).
pub fn env(app: &str) -> Vec<(String, String)> {
    let mut env = Vec::new();
    let clients: Vec<String> =
        approved().iter().filter(|a| a.app == app).filter_map(|a| a.frontend_uid).map(|u| u.to_string()).collect();
    if !clients.is_empty() {
        env.push((service::CLIENTS_ENV.into(), clients.join(",")));
    }
    if let Some(a) = approved().iter().find(|a| a.frontend == app) {
        env.push((service::FRONTEND_ENV.into(), a.app.to_string()));
    }
    env
}

/// Binds the socket of each app in `apps` with a service, before any app
/// runs. One that can't be bound is logged, and that service binds its
/// own, as it does when run by hand. Each is close-on-exec here, so a
/// restart of the session binds them afresh; it's passed only to its
/// own service (child.rs).
pub fn bind(apps: &[App]) {
    let mut all = Vec::new();
    for a in apps.iter().filter(|a| a.service.is_some()) {
        match service::bind(&a.name) {
            Ok(l) => all.push((a.name.clone(), l)),
            Err(e) => eprintln!("neochumby: {}'s service socket: {e}", a.name),
        }
    }
    let _ = LISTENERS.set(all);
}

/// The socket the session bound for `app`'s service, for it to inherit.
pub fn listener(app: &str) -> Option<RawFd> {
    LISTENERS.get()?.iter().find(|(a, _)| a == app).map(|(_, l)| l.as_raw_fd())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::start::tests::app;

    fn frontend(name: &str, of: &str) -> App {
        App { frontend: Some(of.parse().unwrap()), ..app(name, false) }
    }

    #[test]
    fn only_what_the_owner_approved_and_the_manifest_names() {
        let mut apps = vec![app("airplay", false), frontend("nowplaying", "airplay"), frontend("radio", "somafm")];
        let settings = |pairs: &'static [(&'static str, &'static str)]| {
            let mut s = neochumby_proto::Settings::default();
            pairs.iter().for_each(|(k, v)| s.set(k, v).unwrap());
            move |app: &Name| s.frontend(app).map(|f| ("settings", f.clone()))
        };
        // Approved.
        let a = resolve(&apps, settings(&[("frontend_airplay", "nowplaying")]));
        assert_eq!(a, [("airplay".parse().unwrap(), "nowplaying".parse().unwrap())]);
        // Not approved: nothing.
        assert!(resolve(&apps, settings(&[])).is_empty());
        // Named for an app it doesn't say it's for, or one that isn't here.
        assert!(resolve(&apps, settings(&[("frontend_airplay", "radio")])).is_empty());
        assert_eq!(
            eligible(&apps, "airplay", "radio").err(),
            Some("its manifest doesn't say it's this app's frontend")
        );
        assert_eq!(eligible(&apps, "somafm", "radio").err(), Some("the app it's for isn't here"));
        assert_eq!(eligible(&apps, "airplay", "gone").err(), Some("no such app here"));
        // A wasm one, by the same approval: its exec is the runner (apps::load).
        apps[1].wasm = Some("nowplaying.wasm".into());
        assert_eq!(resolve(&apps, settings(&[("frontend_airplay", "nowplaying")])).len(), 1);
        assert!(resolve(&apps, settings(&[])).is_empty());
        apps[1].exec = None;
        assert!(resolve(&apps, settings(&[("frontend_airplay", "nowplaying")])).is_empty());
    }
}
