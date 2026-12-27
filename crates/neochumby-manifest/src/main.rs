//! neochumby-manifest: an app crate's `[package.metadata.neochumby]`, as
//! the `manifest` of key=value lines a Chumby's tree holds for it (read by
//! the session, the apps and neochumbyd). Run on the host by
//! tools/tree.
//!
//!   neochumby-manifest path/to/Cargo.toml
//!
//! Prints the manifest, or fails with what is wrong: a crate not named
//! neochumby-<name>, no metadata, an unknown key, or a value of the wrong
//! kind. Values are strings, except `start`, `button`, `interrupt` and
//! `player`, which are true or false, and the lists `access`, what the app
//! reaches beyond its jail
//! (neochumby_proto::manifest::Word), and `listen`, the TCP ports a
//! `server` program may bind, each written as one comma-separated value.
//! `neochumbyd` is `required` or `optional` (absent: the app never needs
//! one), and an app with a `companion` must set it: only a neochumbyd runs
//! companions. It is stated, not inferred from `companion`. Nothing in the
//! manifest gives an app neochumbyd's admin protocol: nothing does.
//!
//! An app's exec runs in text mode, on a terminal, unless its `access`
//! lists `fb`. In text mode, `font` names its terminal's font (one built
//! in, or a PSF file in its directory), and `tap` what a tap types while the
//! program hasn't asked for the mouse, written to the manifest with
//! escapes ([`escape`]).
//!
//! `frontend` names another app that this one shows in its place, through
//! that app's service (neochumby::service), once the owner approves it: it
//! needs an `exec` or a `wasm`, and may draw in text mode or with `fb`.
//!
//! `wasm` names a binary built for `wasm32-wasip1` in place of an `exec`,
//! run by the session's wasm runner (docs/proposals/0003-wasm-apps.md); the
//! tree's manifest names its module, `<binary>.wasm`. Its front runs in
//! text mode or with `fb`, as an exec's does.

use std::process::ExitCode;

use neochumby_proto::Manifest;
use neochumby_proto::manifest::{KEYS, escape};
use toml::Value;

/// The keys among [`KEYS`] that are true or false:
/// - `start`: the app may be the start app;
/// - `button`: while in front, it gets the top button;
/// - `interrupt`: false if no service may replace it in front;
/// - `player`: a player, which may be a Chumby's default one. It needs an
///   `exec` (that's what a MUSIC button opens) and `speaker` (or `root`) in
///   its `access`.
const FLAGS: &[&str] = &["start", "button", "interrupt", "player"];

/// Other spellings a key may have, as (spelling, key): `colour` for
/// `color`. The key's own spelling wins when both are given.
const SPELLINGS: &[(&str, &str)] = &[("colour", "color")];

/// `key`'s value as a manifest's line has it, if it is of the key's kind;
/// what the value says is [`Manifest::set`]'s to check.
fn line_value(key: &str, v: &Value) -> Result<String, String> {
    let list = |items: &[Value], one: fn(&Value) -> Option<String>, what: &str| match items {
        [] => Err("an empty list; leave it out".to_string()),
        _ => Ok(items.iter().map(one).collect::<Option<Vec<_>>>().ok_or(format!("not a list of {what}"))?.join(",")),
    };
    match (key, v) {
        ("listen", Value::Array(a)) => list(a, |p| p.as_integer().map(|p| p.to_string()), "TCP ports"),
        ("listen", _) => Err("not a list of TCP ports".into()),
        ("access", Value::Array(a)) if a.iter().any(|w| w.as_str() == Some("screen")) => {
            Err(r#""screen" is "fb" now, for an app that draws the screen itself; without it, the app runs in text mode, on a terminal"#.into())
        }
        ("access", Value::Array(a)) => list(a, |w| w.as_str().map(str::to_string), "strings"),
        ("access", _) => Err("not a list of strings".into()),
        (k, Value::Boolean(b)) if FLAGS.contains(&k) => Ok(b.to_string()),
        (k, _) if FLAGS.contains(&k) => Err("not true or false".into()),
        ("tap", Value::String(s)) => Ok(escape(s.as_bytes())),
        // The binary built for wasm32-wasip1, as tools/tree names it.
        ("wasm", Value::String(s)) => Ok(format!("{s}.wasm")),
        (_, Value::String(s)) => Ok(s.clone()),
        _ => Err("not a string".into()),
    }
}

fn manifest(cargo_toml: &str) -> Result<Manifest, String> {
    let doc: Value = toml::from_str(cargo_toml).map_err(|e| format!("not TOML: {e}"))?;
    let package = doc.get("package").ok_or("no [package]")?;
    let name = package.get("name").and_then(Value::as_str).ok_or("no package name")?;
    let app = name.strip_prefix("neochumby-").ok_or(format!("{name}: an app's crate is named neochumby-<name>"))?;
    let meta = package
        .get("metadata")
        .and_then(|m| m.get("neochumby"))
        .and_then(Value::as_table)
        .ok_or("no [package.metadata.neochumby]")?;

    let mut m = Manifest::default();
    for (spelled, v) in meta {
        let key = SPELLINGS.iter().find(|(s, _)| s == spelled).map_or(spelled.as_str(), |(_, k)| k);
        if key != spelled && meta.contains_key(key) {
            continue;
        }
        if !KEYS.contains(&key) {
            return Err(format!("unknown key {key} (known: {})", KEYS.join(", ")));
        }
        line_value(key, v).and_then(|v| m.set(key, &v)).map_err(|e| format!("{key}: {e}"))?;
    }
    if meta.is_empty() {
        return Err("[package.metadata.neochumby] sets nothing".into());
    }
    m.check(app)?;
    Ok(m)
}

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: neochumby-manifest path/to/Cargo.toml");
        return ExitCode::from(2);
    };
    match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|s| manifest(&s)) {
        Ok(m) => {
            print!("{m}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("neochumby-manifest: {path}: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    fn manifest(cargo_toml: &str) -> Result<String, String> {
        super::manifest(cargo_toml).map(|m| {
            // What it writes is what all who read one take.
            assert_eq!(neochumby_proto::Manifest::parse(&m.to_string()).as_ref(), Ok(&m));
            m.to_string()
        })
    }

    #[test]
    fn writes_the_keys_in_order() {
        let m = manifest(
            r#"
            [package]
            name = "neochumby-quake"
            [package.metadata.neochumby]
            interrupt = false
            color = "8c5a28"
            exec = "neochumby-quake"
            button = true
            title = "QUAKE"
            "#,
        )
        .unwrap();
        assert_eq!(m, "title=QUAKE\nexec=neochumby-quake\ncolor=8c5a28\nbutton=true\ninterrupt=false\n");
        let home = "[package]\nname = \"neochumby-home\"\n[package.metadata.neochumby]\nexec = \"neochumby-home\"\nstart = true";
        assert_eq!(manifest(home).unwrap(), "exec=neochumby-home\nstart=true\n");
    }

    #[test]
    fn a_server_alone() {
        let m =
            manifest("[package]\nname = \"neochumby-web\"\n[package.metadata.neochumby]\nserver = \"neochumby-web\"\n");
        assert_eq!(m.unwrap(), "server=neochumby-web\n");
        let m = manifest(&wrap("server = \"w\"\nlisten = [8080, 8443]"));
        assert_eq!(m.unwrap(), "server=w\nlisten=8080,8443\n");
        // No such access word.
        assert!(manifest(&wrap("server = \"w\"\naccess = [\"pairing\"]")).is_err());
        assert!(manifest(&wrap("server = \"w\"\nlisten = [0]")).is_err());
        assert!(manifest(&wrap("server = \"w\"\nlisten = [\"80\"]")).is_err());
        assert!(manifest(&wrap("exec = \"w\"\nlisten = [80]")).is_err(), "no server");
        assert!(manifest(&wrap("daemon = \"w\"")).is_err());
    }

    #[test]
    fn color_or_colour_and_color_wins() {
        assert_eq!(manifest(&wrap("colour = \"8c5a28\"")).unwrap(), "color=8c5a28\n");
        assert_eq!(manifest(&wrap("color = \"112233\"\ncolour = \"8c5a28\"")).unwrap(), "color=112233\n");
    }

    #[test]
    fn refuses_what_a_chumby_could_not_read() {
        assert!(manifest("[package]\nname = \"doom\"\n[package.metadata.neochumby]\ntitle = \"D\"").is_err());
        assert!(manifest("[package]\nname = \"neochumby-x\"").is_err());
        assert!(manifest(&wrap("titel = \"X\"")).is_err());
        assert!(manifest(&wrap("title = \"two\\nlines\"")).is_err());
        assert!(manifest(&wrap("title = 3")).is_err());
        assert!(manifest(&wrap("start = \"true\"")).is_err());
        assert!(manifest(&wrap("title = true")).is_err());
        // Gone with proposal 0002: every app is a plain exec app.
        assert!(manifest(&wrap("home = \"neochumby-x\"")).is_err());
        assert!(manifest(&wrap("shells = [\"wx\"]")).is_err());
    }

    fn wrap(meta: &str) -> String {
        format!("[package]\nname = \"neochumby-x\"\n[package.metadata.neochumby]\n{meta}\n")
    }

    #[test]
    fn neochumbyd_is_required_optional_or_absent() {
        assert_eq!(manifest(&wrap(r#"neochumbyd = "required""#)).unwrap(), "neochumbyd=required\n");
        assert_eq!(manifest(&wrap(r#"neochumbyd = "optional""#)).unwrap(), "neochumbyd=optional\n");
        let e = manifest(&wrap(r#"neochumbyd = "yes""#)).unwrap_err();
        assert!(e.contains(r#"not "required" or "optional""#), "{e}");
    }

    #[test]
    fn access_is_a_list_of_what_the_session_grants() {
        assert_eq!(manifest(&wrap(r#"access = ["fb", "touch"]"#)).unwrap(), "access=fb,touch\n");
        assert_eq!(manifest(&wrap(r#"access = ["root"]"#)).unwrap(), "access=root\n");
        assert_eq!(manifest(&wrap(r#"access = ["speaker", "storage"]"#)).unwrap(), "access=speaker,storage\n");
        for bad in [r#"access = "screen""#, r#"access = ["disk"]"#, r#"access = ["fb", "fb"]"#, "access = []"] {
            assert!(manifest(&wrap(bad)).unwrap_err().starts_with("access:"), "{bad}");
        }
        assert_eq!(manifest(&wrap(r#"access = ["root", "fb"]"#)).unwrap(), "access=fb,root\n");
        assert!(manifest(&wrap(r#"access = ["root", "touch"]"#)).unwrap_err().contains("alone"));
        // The old word for fb, refused with what replaced it.
        let e = manifest(&wrap(r#"access = ["screen", "touch"]"#)).unwrap_err();
        assert!(e.contains(r#""fb""#) && e.contains("text mode"), "{e}");
    }

    #[test]
    fn a_text_mode_app_has_a_font_and_a_tap() {
        let m = manifest(&wrap("exec = \"neochumby-x\"\nfont = \"spleen-8x16\"\ntap = \"q\"")).unwrap();
        assert_eq!(m, "exec=neochumby-x\nfont=spleen-8x16\ntap=q\n");
        let own = manifest(&wrap("exec = \"neochumby-x\"\nfont = \"mine.psfu\"\ntap = \"\\n=\\u001b\\\\\"")).unwrap();
        assert_eq!(own, "exec=neochumby-x\nfont=mine.psfu\ntap=\\n\\x3d\\e\\\\\n");
        for bad in ["font = \"spleen-7x9\"", "font = \"../x.psf\"", "font = \"/x.psfu\""] {
            let e = manifest(&wrap(&format!("exec = \"neochumby-x\"\n{bad}"))).unwrap_err();
            assert!(e.starts_with("font:"), "{bad}: {e}");
        }
        // Not without a terminal: with fb, or without an exec.
        let e = manifest(&wrap("exec = \"neochumby-x\"\nfont = \"spleen-8x16\"\naccess = [\"fb\"]")).unwrap_err();
        assert!(e.starts_with("font:") && e.contains("fb"), "{e}");
        assert!(manifest(&wrap("service = \"neochumby-x\"\ntap = \"q\"")).unwrap_err().starts_with("tap:"));
        assert!(manifest(&wrap("exec = \"neochumby-x\"\ntap = \"\"")).unwrap_err().starts_with("tap:"));
    }

    #[test]
    fn a_frontend_names_another_app_and_has_an_exec_or_a_wasm() {
        let m =
            manifest(&wrap("exec = \"neochumby-x\"\nfrontend = \"airplay\"\naccess = [\"fb\", \"touch\"]")).unwrap();
        assert_eq!(m, "exec=neochumby-x\naccess=fb,touch\nfrontend=airplay\n");
        for bad in ["frontend = \"Air Play\"", "frontend = \"../airplay\"", "frontend = true"] {
            let e = manifest(&wrap(&format!("exec = \"neochumby-x\"\n{bad}"))).unwrap_err();
            assert!(e.starts_with("frontend:"), "{bad}: {e}");
        }
        let m = manifest(&wrap("wasm = \"neochumby-x\"\nfrontend = \"airplay\"")).unwrap();
        assert_eq!(m, "wasm=neochumby-x.wasm\nfrontend=airplay\n");
        let e = manifest(&wrap("service = \"neochumby-x\"\nfrontend = \"airplay\"")).unwrap_err();
        assert!(e.contains("an exec or a wasm"), "{e}");
        assert!(manifest(&wrap("exec = \"neochumby-x\"\nfrontend = \"x\"")).unwrap_err().contains("own"));
    }

    #[test]
    fn a_player_has_an_exec_and_the_speaker() {
        let speaker = r#"access = ["speaker"]"#;
        let m = manifest(&wrap(&format!(
            "exec = \"neochumby-x\"\nservice = \"neochumby-x-service\"\nplayer = true\n{speaker}"
        )))
        .unwrap();
        assert_eq!(m, "exec=neochumby-x\nservice=neochumby-x-service\nplayer=true\naccess=speaker\n");
        let root = manifest(&wrap("exec = \"neochumby-x\"\nplayer = true\naccess = [\"root\"]")).unwrap();
        assert_eq!(root, "exec=neochumby-x\nplayer=true\naccess=root\n");
        // No exec, or nothing to play through.
        assert!(
            manifest(&wrap(&format!("service = \"neochumby-x\"\nplayer = true\n{speaker}")))
                .unwrap_err()
                .starts_with("player:")
        );
        for access in ["", r#"access = ["fb", "touch"]"#] {
            let e = manifest(&wrap(&format!("exec = \"neochumby-x\"\nplayer = true\n{access}"))).unwrap_err();
            assert!(e.starts_with("player:") && e.contains("speaker"), "{e}");
        }
        assert_eq!(manifest(&wrap("service = \"neochumby-x\"\nplayer = false")).unwrap(), "service=neochumby-x\n");
        assert!(manifest(&wrap("exec = \"neochumby-x\"\nplayer = \"yes\"")).is_err());
    }

    #[test]
    fn wasm_names_a_module_in_place_of_exec() {
        assert_eq!(manifest(&wrap("wasm = \"neochumby-x\"")).unwrap(), "wasm=neochumby-x.wasm\n");
        assert_eq!(
            manifest(&wrap("wasm = \"neochumby-x\"\nfont = \"spleen-8x16\"")).unwrap(),
            "wasm=neochumby-x.wasm\nfont=spleen-8x16\n"
        );
        let both = manifest(&wrap("exec = \"neochumby-x\"\nwasm = \"neochumby-x\"")).unwrap_err();
        assert!(both.starts_with("wasm:"), "{both}");
    }

    #[test]
    fn a_companion_needs_neochumbyd() {
        let c = "service = \"neochumby-x\"\ncompanion = \"neochumby-x-companion\"";
        let e = manifest(&wrap(c)).unwrap_err();
        assert!(e.starts_with("companion:"), "{e}");
        for needs in ["required", "optional"] {
            let m = manifest(&wrap(&format!("{c}\nneochumbyd = \"{needs}\""))).unwrap();
            assert!(m.ends_with(&format!("companion=neochumby-x-companion\nneochumbyd={needs}\n")), "{m}");
        }
    }
}
