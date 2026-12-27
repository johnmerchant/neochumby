//! The apps in the tree: each a directory apps/<name>/ holding a `manifest`
//! ([`neochumby_proto::manifest::Manifest`]: the same reader and writer at
//! both ends), file names relative to the app's directory. An app whose
//! manifest isn't one is logged and left out.
//!
//! An app may have any of these. The session (neochumby) and the apps
//! agree on the tree through NEOCHUMBY_ROOT.
//!
//! An app's exec runs in **text mode** unless its access lists `fb`, root
//! or not: its stdin and stdout are a terminal of its own, which the
//! session shows on the screen (neochumby::term), with touches arriving on
//! stdin. With `fb`, it has the framebuffer and draws on it itself.

use std::io;
use std::path::{Path, PathBuf};

use neochumby_proto::Name;
use neochumby_proto::manifest::{self, Manifest};
pub use neochumby_proto::manifest::{Access, Font, Needs, Word};

use crate::conf;
use crate::fb::rgb;

#[derive(Clone, Debug)]
pub struct App {
    /// apps/<name>/ in the tree; `name` is how neochumbyd knows it.
    pub dir: PathBuf,
    pub name: Name,
    pub title: Option<String>,
    pub exec: Option<PathBuf>,
    pub color: u16,
    pub service: Option<PathBuf>,
    /// It has a companion: the session opens it for the app
    /// (neochumby::companion).
    pub companion: bool,
    pub needs: Needs,
    /// It may be the start app: it promises to open other apps and CHUMBY
    /// MODE through the session, to keep running, and to handle the top
    /// button (a `button` line on its pipe, or NEOCHUMBY_REASON=button).
    pub start: bool,
    /// While it's in front, the start app's service may replace it (unless
    /// its manifest says `interrupt=false`).
    pub interrupt: bool,
    /// While it's in front, it has the top button (neochumby::input::Squeeze),
    /// and a press doesn't return to the start app.
    pub button: bool,
    /// A player: it may be this Chumby's default player, which start
    /// apps open for MUSIC (NEOCHUMBY_PLAYER). It promises that its service
    /// pauses and resumes on the session's `pause` and `resume` lines.
    pub player: bool,
    /// Its transition: given the screen as one app leaves and as the next
    /// has drawn, it streams the frames between them (the session's
    /// transition.rs).
    pub transition: Option<PathBuf>,
    /// What it reaches beyond its jail.
    pub access: Access,
    /// Its terminal's font in text mode, as its manifest names it: a
    /// built-in font, or a PSF file in its directory (term::font).
    pub font: Option<Font>,
    /// What a tap types in text mode while the program hasn't asked for
    /// the mouse.
    pub tap: Vec<u8>,
    /// The app it shows, as a frontend (`frontend=airplay`): with the
    /// owner's approval it reaches that app's service (neochumby::service)
    /// and is opened in its place.
    pub frontend: Option<Name>,
    /// Its front is a WebAssembly module (`wasm=`), which the tree's runner
    /// (neochumby-wasm) runs: `exec` is then the runner.
    pub wasm: Option<PathBuf>,
    /// Installed from the catalog (`source=catalog`): untrusted. It is
    /// never given root, system, terminal, logs or network, whatever its
    /// manifest says.
    pub catalog: bool,
}

/// The runner of wasm apps, in the tree beside the session.
pub const WASM_RUNNER: &str = "neochumby-wasm";
/// What the session tells the runner: the module, and that the owner
/// trusts the app (neochumby_wasm's WASM_ENV and TRUSTED_ENV). Only the
/// session sets them: neither is passed on from its own environment.
pub const WASM_ENV: &str = "NEOCHUMBY_WASM";
pub const WASM_TRUSTED_ENV: &str = "NEOCHUMBY_WASM_TRUSTED";

impl App {
    /// Whether it can run here: what it needs of a neochumbyd it has.
    pub fn runnable(&self) -> bool {
        self.needs != Needs::Required || conf::paired().is_some()
    }

    /// Whether its exec runs in text mode, on a terminal the session
    /// shows: unless it draws the screen itself (`fb`), root or not.
    pub fn text(&self) -> bool {
        !self.access.has(Word::Fb)
    }

    /// Whether this Chumby's owner trusts it: named in `trusted`, app names
    /// separated by `:`, in its settings from neochumbyd (`neochumbyd set
    /// NAME trusted=clock:weather`), else in the stick's neochumby.conf. On a
    /// kernel without seccomp, the runner runs a catalog app only
    /// if it is trusted.
    pub fn trusted(&self) -> bool {
        let server = conf::settings(crate::settings::SETTINGS).trusted;
        let list = if server.is_empty() { conf::settings(conf::CONF).trusted } else { server };
        list.contains(&self.name)
    }
}

/// The app in `dir`, from its manifest: [`io::ErrorKind::NotFound`] if it
/// has none, and [`io::ErrorKind::InvalidData`] if it isn't one, or `dir`'s
/// name isn't an app's.
pub fn load(dir: &Path) -> io::Result<App> {
    let m = Manifest::read(dir)?;
    let bad = |why: String| io::Error::new(io::ErrorKind::InvalidData, why);
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let name: Name = name.parse().map_err(|e| bad(format!("{name:?}: {e}")))?;
    m.check(&name).map_err(bad)?;
    let file = |f: Option<manifest::FileName>| f.map(|f| dir.join(f));
    let wasm = file(m.wasm);
    // A wasm app's front is the runner, from the tree (apps/<name>/../..).
    let runner = || Some(dir.parent()?.parent()?.join(WASM_RUNNER));
    Ok(App {
        dir: dir.to_path_buf(),
        name,
        title: m.title,
        exec: file(m.exec).or_else(|| wasm.as_ref().and_then(|_| runner())),
        color: m.color.map_or(rgb(220, 160, 40), |c| rgb(c.r, c.g, c.b)),
        service: file(m.service),
        companion: m.companion.is_some(),
        needs: m.needs,
        start: m.start,
        interrupt: m.interrupt,
        button: m.button,
        player: m.player,
        transition: file(m.transition),
        access: if m.catalog.is_some() { m.access.for_catalog() } else { m.access },
        font: m.font,
        tap: m.tap,
        frontend: m.frontend,
        wasm,
        catalog: m.catalog.is_some(),
    })
}

/// The tree: NEOCHUMBY_ROOT, which the session sets for what it runs, or
/// the directory of the running binary (the session's own).
pub fn root() -> PathBuf {
    std::env::var_os("NEOCHUMBY_ROOT")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)))
        .unwrap_or_else(|| crate::conf::STICK_TREE.into())
}

/// This program's own binary, to run it again (on a terminal, say): /proc's
/// link to it, else its absolute argv[0], as the session starts apps. A
/// jail without `system` has no /proc.
pub fn exe() -> Option<PathBuf> {
    std::env::current_exe().ok().or_else(|| {
        let p = PathBuf::from(std::env::args_os().next()?);
        p.is_absolute().then_some(p)
    })
}

/// Every app in the tree, in name order. One that can't be read is logged
/// and left out; a directory without a manifest is no app.
pub fn all(root: &Path) -> Vec<App> {
    let mut dirs: Vec<PathBuf> =
        std::fs::read_dir(root.join("apps")).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    dirs.sort();
    let app = |d: &PathBuf| match load(d) {
        Ok(app) => Some(app),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => {
            eprintln!("neochumby: {}: {e}; left out", d.display());
            None
        }
    };
    dirs.iter().filter_map(app).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_mode_unless_it_draws() {
        let dir = std::env::temp_dir().join(format!("neochumby-apps-{}", std::process::id()));
        for (name, manifest, text) in [
            ("htop", "exec=x\nfont=spleen-6x12\ntap=\\n\n", true),
            ("doom", "exec=x\naccess=fb,touch\n", false),
            ("classic", "exec=x\naccess=root,fb\n", false),
        ] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("manifest"), manifest).unwrap();
            let app = load(&dir.join(name)).unwrap();
            assert_eq!(app.text(), text, "{name}");
            if text {
                assert_eq!((app.font, app.tap.as_slice()), (Some(Font::Builtin("spleen-6x12")), &b"\n"[..]));
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_apps_with_a_manifest_that_is_one() {
        let root = std::env::temp_dir().join(format!("neochumby-apps-all-{}", std::process::id()));
        for (name, manifest) in [
            ("good", Some("title=Good\nexec=x\n")),
            ("bad-word", Some("exec=x\naccess=fb,everything\n")),
            ("bad-key", Some("exec=x\nexce=y\n")),
            ("Bad Name", Some("exec=x\n")),
            ("store", Some("wasm=x.wasm\naccess=fb,network\nsource=catalog\ncrate=neochumby-store@1.0.0\n")),
            ("none", None),
        ] {
            let dir = root.join("apps").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(m) = manifest {
                std::fs::write(dir.join("manifest"), m).unwrap();
            }
        }
        let all = all(&root);
        assert_eq!(all.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["good", "store"]);
        // From the catalog: never the network, whatever its manifest says.
        assert_eq!(all[1].access, Access::NONE.with(Word::Fb));
        assert_eq!(all[1].exec, Some(root.join(WASM_RUNNER)));
        std::fs::remove_dir_all(root).unwrap();
    }
}
