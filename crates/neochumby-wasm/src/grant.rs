//! What a module may import, by what its manifest grants. Every import is
//! checked before the module runs a single instruction: one the app isn't
//! granted, or one nothing provides, refuses the module, rather than leaving
//! it unlinked to trap later.

use neochumby_proto::manifest::{Manifest, Word};
use neochumby_wamr::{Import, ImportKind};

/// What an import needs granted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Nothing,
    /// A word of its `access`.
    Word(Word),
    /// `frontend` in its manifest: only a frontend has a service.
    Frontend,
}

/// What the host's import `module`.`name` needs; None for no such import.
pub fn needs(module: &str, name: &str) -> Option<Need> {
    match (module, name) {
        ("wasi_snapshot_preview1", n) if crate::host::WASI.iter().any(|f| f.name == n) => Some(Need::Nothing),
        ("neochumby", "fb_size" | "fb_fill" | "fb_blit" | "fb_text") => Some(Need::Word(Word::Fb)),
        ("neochumby", "touch_poll") => Some(Need::Word(Word::Touch)),
        ("neochumby", "accel") => Some(Need::Word(Word::Accel)),
        ("neochumby", "service_read" | "service_write" | "service_wait") => Some(Need::Frontend),
        ("neochumby", n) if crate::host::ALWAYS.contains(&n) => Some(Need::Nothing),
        _ => None,
    }
}

/// Whether `imports` are all granted to the app of `manifest`, and linked;
/// else why not, naming the first that isn't.
pub fn check(imports: &[Import], manifest: &Manifest) -> Result<(), String> {
    for i in imports {
        let what = format!("{}.{}", i.module, i.name);
        if i.kind != ImportKind::Func {
            return Err(format!("it imports {what}, which isn't a function: the host gives only functions"));
        }
        match needs(&i.module, &i.name) {
            None => return Err(format!("it imports {what}, which the host doesn't have")),
            Some(Need::Frontend) if manifest.frontend.is_none() => {
                return Err(format!("it imports {what}, which needs a \"frontend\" in its manifest"));
            }
            Some(Need::Word(w)) if !manifest.access.has(w) => {
                return Err(format!("it imports {what}, which needs \"{w}\" in its access"));
            }
            Some(_) if !i.linked => return Err(format!("it imports {what} with the wrong type")),
            Some(_) => {}
        }
    }
    Ok(())
}

/// Whether a catalog app's `manifest` asks for anything a catalog app is
/// never given: some words ([`Word::never_for_catalog`]), and another app's
/// service.
pub fn catalog_allowed(manifest: &Manifest) -> Result<(), String> {
    if manifest.frontend.is_some() {
        return Err("a catalog app is never another app's frontend".into());
    }
    match manifest.access.words().find(|w| w.never_for_catalog()) {
        Some(w) => Err(format!("a catalog app is never granted \"{w}\"")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn import(module: &str, name: &str, linked: bool) -> Import {
        Import { module: module.into(), name: name.into(), kind: ImportKind::Func, linked }
    }

    fn granted(words: &[Word]) -> Manifest {
        Manifest { access: words.iter().copied().collect(), ..Manifest::default() }
    }

    #[test]
    fn imports_need_their_words() {
        let blit = [import("neochumby", "fb_blit", true), import("wasi_snapshot_preview1", "fd_write", true)];
        assert!(check(&blit, &granted(&[Word::Fb])).is_ok());
        let e = check(&blit, &granted(&[Word::Touch])).unwrap_err();
        assert!(e.contains("neochumby.fb_blit") && e.contains("\"fb\""), "{e}");
        assert!(check(&[import("neochumby", "now_ms", true)], &granted(&[])).is_ok());
        assert!(check(&[import("neochumby", "touch_poll", true)], &granted(&[Word::Fb])).is_err());
    }

    #[test]
    fn only_a_frontend_has_a_service() {
        let reads = [import("neochumby", "service_read", true)];
        let e = check(&reads, &granted(&Word::ALL)).unwrap_err();
        assert!(e.contains("neochumby.service_read") && e.contains("\"frontend\" in its manifest"), "{e}");
        let frontend = Manifest { frontend: Some("airplay".parse().unwrap()), ..Manifest::default() };
        assert!(check(&reads, &frontend).is_ok());
        assert!(check(&[import("neochumby", "fb_fill", true)], &frontend).is_err());
    }

    #[test]
    fn unknown_unlinked_and_non_functions_are_refused() {
        let none = granted(&[Word::Fb, Word::Touch, Word::Speaker, Word::Accel, Word::Network, Word::System]);
        for i in [
            import("wasi_snapshot_preview1", "path_open", false),
            import("wasi_snapshot_preview1", "sock_accept", false),
            import("env", "system", false),
            import("neochumby", "fb_blit", false),
        ] {
            assert!(check(std::slice::from_ref(&i), &none).is_err(), "{i:?}");
        }
        let mut mem = import("env", "memory", true);
        mem.kind = ImportKind::Memory;
        assert!(check(&[mem], &none).unwrap_err().contains("isn't a function"));
    }

    #[test]
    fn catalog_apps_never_get_root_system_terminal_or_network() {
        assert!(catalog_allowed(&granted(&[Word::Fb, Word::Touch, Word::Speaker, Word::Accel])).is_ok());
        for w in Word::ALL.into_iter().filter(|w| w.never_for_catalog()) {
            assert!(catalog_allowed(&granted(&[Word::Fb, w])).unwrap_err().contains(w.as_str()));
        }
        let frontend = Manifest { frontend: Some("airplay".parse().unwrap()), ..granted(&[Word::Fb]) };
        assert!(catalog_allowed(&frontend).unwrap_err().contains("frontend"));
    }
}
