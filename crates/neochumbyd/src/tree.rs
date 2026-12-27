//! Which apps in the tree may be a Chumby's start app: those whose
//! manifest says `start=true` and has an `exec`, and doesn't take the top
//! button (`button=true`). A Chumby refuses any
//! other name as its `start` setting and opens `home` instead, so the
//! settings suggest these (`neochumbyd set`, `neochumbyd list`).
//!
//! Likewise its players, for the `player` setting: those whose manifest
//! says `player=true` and has an `exec`. A Chumby refuses any other name,
//! and uses [`DEFAULT_PLAYER`] if it's one, else the first by name.

use std::io::ErrorKind;
use std::path::Path;

use neochumby_proto::{Manifest, Name};

/// The app a Chumby opens when its `start` names no start app.
pub const HOME: &str = "home";
/// The player a Chumby uses when its `player` names none, if it's here.
pub const DEFAULT_PLAYER: &str = "somafm";

/// The start apps in `tree`, in name order.
pub fn start_apps(tree: &Path) -> Vec<Name> {
    apps_where(tree, |m| m.start && m.exec.is_some() && !m.button)
}

/// The players in `tree`, in name order.
pub fn players(tree: &Path) -> Vec<Name> {
    apps_where(tree, |m| m.player && m.exec.is_some())
}

fn apps_where(tree: &Path, test: impl Fn(&Manifest) -> bool) -> Vec<Name> {
    apps(tree).into_iter().filter(|(_, m)| test(m)).map(|(n, _)| n).collect()
}

/// The apps in `tree`, in name order: each directory of apps/ that is
/// named as an app is and has a manifest.
pub fn apps(tree: &Path) -> Vec<(Name, Manifest)> {
    let dirs = std::fs::read_dir(tree.join("apps")).into_iter().flatten().flatten();
    let mut apps: Vec<(Name, Manifest)> = dirs
        .filter_map(|e| {
            let name = e.file_name().to_str()?.parse().ok()?;
            Some((name, manifest(&e.path())?))
        })
        .collect();
    apps.sort_by(|(a, _), (b, _)| a.cmp(b));
    apps
}

/// The manifest of the app in `dir`, if it has one; one that can't be read
/// is said, and is none.
pub fn manifest(dir: &Path) -> Option<Manifest> {
    match Manifest::read(dir) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => {
            eprintln!("neochumbyd: {}'s manifest: {e}", dir.display());
            None
        }
    }
}

/// The start apps, as a line for a person.
pub fn hint(apps: &[Name]) -> String {
    if apps.is_empty() {
        format!("no start apps in the tree (start = true in a manifest); a Chumby opens {HOME}")
    } else {
        format!("start apps in the tree: {}", apps.join(", "))
    }
}

/// The player a Chumby uses when its `player` names none of `apps`.
pub fn default_player(apps: &[Name]) -> Option<&Name> {
    apps.iter().find(|a| **a == DEFAULT_PLAYER).or(apps.first())
}

/// The players, as a line for a person.
pub fn player_hint(apps: &[Name]) -> String {
    match default_player(apps) {
        None => "no players in the tree (player = true in a manifest); MUSIC buttons do nothing".into(),
        Some(d) => format!("players in the tree: {} (unless player= names one, {d})", apps.join(", ")),
    }
}

/// What to tell the owner about Chumby `name`'s `player` setting: None if
/// it's unset, or names a player here.
pub fn player_note(name: &Name, player: Option<&Name>, apps: &[Name]) -> Option<String> {
    let m = player.filter(|m| !apps.contains(m))?;
    let uses = default_player(apps).map_or("none".to_string(), |d| format!("{d} instead"));
    Some(format!(
        "player={m} isn't a player in the tree, so it uses {uses}; to choose one: neochumbyd set {name} player=<app>"
    ))
}

/// What to tell the owner about Chumby `name`'s start app, given its
/// `start` setting: None if it names a start app here.
pub fn start_note(name: &Name, start: Option<&Name>, apps: &[Name]) -> Option<String> {
    let others: Vec<&str> = apps.iter().map(Name::as_str).filter(|a| *a != HOME).collect();
    let suggest = match others[..] {
        [] => String::new(),
        [one] => format!("; to start with it: neochumbyd set {name} start={one}"),
        _ => format!("; to start with one: neochumbyd set {name} start=<{}>", others.join("|")),
    };
    match start {
        None => Some(format!("start not set, so it opens {HOME}{suggest}")),
        Some(s) if !apps.contains(s) => {
            Some(format!("start={s} isn't a start app in the tree, so it opens {HOME}{suggest}"))
        }
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> Name {
        s.parse().unwrap()
    }

    #[test]
    fn finds_and_suggests_start_apps() {
        let tree = std::env::temp_dir().join(format!("neochumbyd-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tree);
        for (app, manifest) in [
            ("home", "exec=neochumby-home\nstart=true\n"),
            ("wx", "title=WX\nexec=neochumby-wx\nstart=true\n"),
            ("doom", "exec=neochumby-doom\nbutton=true\n"),
            // Not start apps: says false, or has nothing to run.
            ("quake", "exec=neochumby-quake\nstart=false\n"),
            ("airplay", "service=neochumby-airplay\nstart=true\n"),
            // Nor one that takes the button, which then couldn't bring it back.
            ("arcade", "exec=neochumby-arcade\nstart=true\nbutton=true\n"),
            // Nor one whose manifest isn't one.
            ("broken", "exec=neochumby-broken\nstart=true\nstart=true\n"),
        ] {
            std::fs::create_dir_all(tree.join("apps").join(app)).unwrap();
            std::fs::write(tree.join("apps").join(app).join("manifest"), manifest).unwrap();
        }
        let apps = start_apps(&tree);
        assert_eq!(apps, ["home", "wx"]);
        assert_eq!(hint(&apps), "start apps in the tree: home, wx");
        assert_eq!(hint(&[]), "no start apps in the tree (start = true in a manifest); a Chumby opens home");

        assert_eq!(start_note(&name("kitchen"), Some(&name("wx")), &apps), None);
        assert_eq!(start_note(&name("kitchen"), Some(&name("home")), &apps), None);
        assert_eq!(
            start_note(&name("kitchen"), None, &apps).unwrap(),
            "start not set, so it opens home; to start with it: neochumbyd set kitchen start=wx"
        );
        assert_eq!(
            start_note(&name("kitchen"), Some(&name("doom")), &apps).unwrap(),
            "start=doom isn't a start app in the tree, so it opens home; to start with it: neochumbyd set kitchen start=wx"
        );
        let more = ["classic", "home", "wx"].map(name);
        assert_eq!(
            start_note(&name("kitchen"), None, &more).unwrap(),
            "start not set, so it opens home; to start with one: neochumbyd set kitchen start=<classic|wx>"
        );
        assert_eq!(start_note(&name("kitchen"), None, &[name("home")]).unwrap(), "start not set, so it opens home");
        let _ = std::fs::remove_dir_all(&tree);
    }

    #[test]
    fn finds_players_and_the_default() {
        let tree = std::env::temp_dir().join(format!("neochumbyd-player-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tree);
        for (app, manifest) in [
            ("somafm", "exec=neochumby-somafm\nservice=neochumby-somafm-service\nplayer=true\n"),
            ("jazz", "exec=neochumby-jazz\nplayer=true\n"),
            // Not players: nothing to open, or not saying so.
            ("airplay", "service=neochumby-airplay\nplayer=true\n"),
            ("doom", "exec=neochumby-doom\nplayer=false\n"),
        ] {
            std::fs::create_dir_all(tree.join("apps").join(app)).unwrap();
            std::fs::write(tree.join("apps").join(app).join("manifest"), manifest).unwrap();
        }
        let apps = players(&tree);
        assert_eq!(apps, ["jazz", "somafm"]);
        assert_eq!(default_player(&apps), Some(&name("somafm")));
        assert_eq!(default_player(&apps[..1]), Some(&name("jazz")));
        assert_eq!(default_player(&[]), None);
        assert_eq!(player_hint(&apps), "players in the tree: jazz, somafm (unless player= names one, somafm)");
        assert!(player_hint(&[]).starts_with("no players"));

        assert_eq!(player_note(&name("kitchen"), None, &apps), None);
        assert_eq!(player_note(&name("kitchen"), Some(&name("jazz")), &apps), None);
        assert_eq!(
            player_note(&name("kitchen"), Some(&name("doom")), &apps).unwrap(),
            "player=doom isn't a player in the tree, so it uses somafm instead; to choose one: neochumbyd set kitchen player=<app>"
        );
        assert!(player_note(&name("kitchen"), Some(&name("doom")), &[]).unwrap().contains("so it uses none;"));
        let _ = std::fs::remove_dir_all(&tree);
    }
}
