//! Installing a catalog app, `crate:NAME@VERSION`, into the tree as
//! `apps/<app>/`, where the crate is `neochumby-<app>`:
//!
//! 1. Its entry in crates.io's sparse index: the version must be there and
//!    not yanked, and gives the `.crate`'s sha256 (`cksum`).
//! 2. The `.crate`, from static.crates.io, checked against it. Its
//!    Cargo.toml is the app's manifest (crates.io's API doesn't show
//!    `package.metadata`): [`Meta::parse`] checks it against the schema and
//!    the catalog's access policy. A crate that ships an `.aot`, or names
//!    one, is refused: an `.aot` is native code, and is only ever compiled
//!    here.
//! 3. A signature for each `.wasm` its metadata pins, the app's and its
//!    companion's: one of GitHub's artifact attestations for that sha256
//!    must verify here, as a Sigstore bundle, as built by a workflow of
//!    the crate's repository (sigstore.rs). An app without one is refused,
//!    whoever asks, and nothing overrides it.
//! 4. Each `.wasm`, over HTTPS, checked against its sha256 and that it is
//!    bytecode, and kept: an asset that later changes or goes doesn't
//!    change an installed app.
//! 5. [`Plan::summary`] for the owner, who approves it ([`Plan::approve`]):
//!    on a terminal y/N, else `--yes --access` naming the very access words
//!    and companion hosts it asks. An update that asks for nothing the
//!    installed version didn't have needs only `--yes`, and `serve` applies
//!    one by itself (update.rs).
//! 6. [`Plan::write`]: compiles the `.aot` (wamrc.rs), if there is a
//!    wamrc, and puts the app in the tree, in a directory beside it renamed
//!    into place, with a manifest only the installer writes
//!    (`source=catalog`).

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use neochumby_proto::catalog::{Krate, Release};
use neochumby_proto::manifest::{Access, Aot, Color, Companion, FILE as MANIFEST, Needs, Word};
use neochumby_proto::{Manifest, Name, Sha256};

use super::http::{Http, JSON_LIMIT};
use super::sigstore::{self, Expect, Verified};
use super::wamrc::Wamrc;
use super::{is_bytecode, sha256};

/// The keyword every catalog crate carries.
pub const KEYWORD: &str = "neochumby-app";
/// The largest `.crate` taken (crates.io's own limit is 10 MB).
pub const CRATE_LIMIT: u64 = 16 << 20;
/// The largest `.wasm` taken.
pub const WASM_LIMIT: u64 = 32 << 20;
/// The most a `.crate` may unpack to.
const UNPACKED_LIMIT: u64 = 256 << 20;
/// What an installed app's files are called, in its directory.
pub const APP_WASM: &str = "app.wasm";
pub const APP_AOT: &str = "app.aot";
const COMPANION_WASM: &str = "companion.wasm";

/// A pinned catalog app: `crate:NAME@VERSION`, as `neochumbyd install`
/// takes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec(pub Release);

impl std::ops::Deref for Spec {
    type Target = Release;
    fn deref(&self) -> &Release {
        &self.0
    }
}

impl Spec {
    /// `crate:NAME@VERSION`; the version is required.
    pub fn parse(s: &str) -> Result<Spec, String> {
        let rest = s.strip_prefix("crate:").ok_or_else(|| format!("{s}: a catalog app is named crate:NAME@VERSION"))?;
        if !rest.contains('@') {
            return Err(format!("{s}: which version? crate:{rest}@VERSION (none is chosen for you)"));
        }
        rest.parse().map(Spec)
    }

    /// Its file's path in the sparse index (after its root): `1/a`, `2/ab`,
    /// `3/a/abc`, or `ab/cd/abcd...`.
    /// The last, as every catalog crate's name is longer than three.
    pub fn index_path(&self) -> String {
        let n = self.krate.to_string();
        format!("{}/{}/{n}", &n[..2], &n[2..4])
    }
}

impl std::fmt::Display for Spec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "crate:{}", self.0)
    }
}

/// A prebuilt module the metadata pins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    pub url: String,
    pub sha256: Sha256,
}

/// What a catalog crate's Cargo.toml says of its app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub title: String,
    pub color: Option<Color>,
    /// Its access words: only ones a catalog app may have.
    pub access: Access,
    /// Whether it needs neochumbyd: always, with a companion.
    pub needs: Needs,
    /// Its companion's hosts.
    pub network: Vec<String>,
    pub repository: String,
    pub app: Module,
    pub companion: Option<Module>,
}

impl Meta {
    /// Reads and checks the Cargo.toml of `spec`'s `.crate`.
    pub fn parse(cargo_toml: &str, spec: &Spec) -> Result<Meta, String> {
        let t: toml::Table = toml::from_str(cargo_toml).map_err(|e| format!("its Cargo.toml: {e}"))?;
        let pkg = t.get("package").and_then(|p| p.as_table()).ok_or("its Cargo.toml has no [package]")?;
        let s = |k: &str| pkg.get(k).and_then(|v| v.as_str());
        if s("name") != Some(&spec.krate.to_string()) || s("version") != Some(spec.version.as_str()) {
            return Err(format!("its Cargo.toml is for another crate or version than {spec}"));
        }
        let keywords = pkg.get("keywords").and_then(|k| k.as_array());
        if !keywords.is_some_and(|k| k.iter().any(|w| w.as_str() == Some(KEYWORD))) {
            return Err(format!("it isn't a catalog app: it has no \"{KEYWORD}\" keyword"));
        }
        let repository = s("repository").ok_or("it names no repository")?;
        if !repository.starts_with("https://") {
            return Err(format!("its repository, {repository}, isn't an HTTPS URL"));
        }
        let m = pkg
            .get("metadata")
            .and_then(|m| m.get("neochumby"))
            .and_then(|m| m.as_table())
            .ok_or("it has no [package.metadata.neochumby]")?;
        if names_aot(m) {
            return Err("its metadata names an .aot: compiled code is never taken from an author".into());
        }
        let text = |k: &str| -> Result<Option<String>, String> {
            match m.get(k) {
                None => Ok(None),
                Some(v) => match v.as_str() {
                    Some(v) if value_ok(v) => Ok(Some(v.to_string())),
                    _ => Err(format!("its {k} isn't a line of text without =")),
                },
            }
        };
        let words = |k: &str| -> Result<Vec<String>, String> {
            let Some(v) = m.get(k) else { return Ok(Vec::new()) };
            let list = v.as_array().ok_or(format!("its {k} isn't a list"))?;
            let mut out: Vec<String> = Vec::new();
            for w in list {
                let w =
                    w.as_str().filter(|w| value_ok(w) && !w.contains(',')).ok_or(format!("its {k} has a bad entry"))?;
                if !out.iter().any(|o| o == w) {
                    out.push(w.to_string());
                }
            }
            Ok(out)
        };

        let title = text("title")?.filter(|t| !t.trim().is_empty()).ok_or("it has no title")?;
        if title.chars().count() > 32 {
            return Err("its title is longer than 32 characters".into());
        }
        let color = text("color")?
            .map(|c| c.parse::<Color>())
            .transpose()
            .map_err(|_| "its color isn't six hex digits (336699)")?;
        let mut access = Access::NONE;
        for w in words("access")? {
            let w: Word = w
                .parse()
                .map_err(|_| format!("it asks for \"{w}\", which isn't an access word a catalog app may have"))?;
            if w.never_for_catalog() {
                let why = if w == Word::Network {
                    "; a catalog app's network is its companion's, host by host (network = [...])"
                } else {
                    ""
                };
                return Err(format!("it asks for \"{w}\", which a catalog app is never granted{why}"));
            }
            access = access.with(w);
        }
        let network = words("network")?;
        if let Some(h) = network.iter().find(|h| !valid_host(h)) {
            return Err(format!("its network names {h}, which isn't a host name"));
        }

        let wasm = m.get("wasm").and_then(|w| w.as_table()).ok_or("it has no [package.metadata.neochumby.wasm]")?;
        if let Some(k) = wasm.keys().find(|k| *k != "app" && *k != "companion") {
            return Err(format!("its wasm table has {k}: only app and companion"));
        }
        let module = |k: &str| -> Result<Option<Module>, String> {
            let Some(v) = wasm.get(k) else { return Ok(None) };
            let t = v.as_table().ok_or(format!("its wasm.{k} isn't {{ url, sha256 }}"))?;
            let url = t.get("url").and_then(|u| u.as_str()).ok_or(format!("its wasm.{k} has no url"))?;
            let sum = t.get("sha256").and_then(|u| u.as_str()).ok_or(format!("its wasm.{k} has no sha256"))?;
            // HTTPS only: Http::check_url, before anything is fetched.
            if !value_ok(url) {
                return Err(format!("its wasm.{k} isn't a URL: {url}"));
            }
            let sha256 = digest(sum).ok_or(format!("its wasm.{k}'s sha256 isn't 64 hex digits"))?;
            Ok(Some(Module { url: url.into(), sha256 }))
        };
        let app = module("app")?.ok_or("its wasm table has no app")?;
        let companion = module("companion")?;

        let needs = match text("neochumbyd")? {
            None if companion.is_some() => Needs::Required,
            None => Needs::Optional,
            Some(n) => n.parse().map_err(|_| format!("its neochumbyd is {n}: required or optional"))?,
        };
        if companion.is_some() && needs != Needs::Required {
            return Err("it has a companion, so neochumbyd = \"required\"".into());
        }
        if !network.is_empty() && companion.is_none() {
            return Err("it names network hosts but has no companion to use them".into());
        }
        let meta = Meta { title, color, access, needs, network, repository: repository.into(), app, companion };
        // What it gets must be a manifest, by the rules of every app's.
        let m = meta.manifest(spec, None);
        match Manifest::parse(&m.to_string()) {
            Ok(read) if read == m => m.check(spec.app().as_str())?,
            Ok(_) => return Err("its manifest wouldn't say what its Cargo.toml does".into()),
            Err(e) => return Err(format!("its {e}")),
        }
        Ok(meta)
    }

    /// The tree manifest it gets, as `release`, with its compiled code if
    /// it has any.
    pub fn manifest(&self, release: &Release, aot: Option<Aot>) -> Manifest {
        let file = |n: &str| n.parse().expect("a file's name");
        Manifest {
            title: Some(self.title.clone()),
            wasm: Some(file(APP_WASM)),
            aot,
            color: self.color,
            companion: self.companion.as_ref().map(|_| Companion::File(file(COMPANION_WASM))),
            network: self.network.clone(),
            needs: self.needs,
            access: self.access,
            catalog: Some(release.clone()),
            ..Manifest::default()
        }
    }

    /// GitHub's owner and repository, if the repository is on GitHub.
    pub fn github(&self) -> Option<(String, String)> {
        let rest = self.repository.strip_prefix("https://github.com/")?;
        let mut parts = rest.trim_end_matches('/').split('/');
        let owner = parts.next().filter(|o| !o.is_empty())?;
        let repo = parts.next().map(|r| r.trim_end_matches(".git")).filter(|r| !r.is_empty())?;
        let ok = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
        (ok(owner) && ok(repo)).then(|| (owner.to_string(), repo.to_string()))
    }
}

/// A SHA-256 as someone else wrote it: in either case.
pub fn digest(hex: &str) -> Option<Sha256> {
    hex.to_ascii_lowercase().parse().ok()
}

/// Whether any key at or below `t` is `aot`.
fn names_aot(t: &toml::Table) -> bool {
    t.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("aot")
            || v.as_table().is_some_and(names_aot)
            || v.as_array().is_some_and(|a| a.iter().any(|e| e.as_table().is_some_and(names_aot)))
    })
}

/// Whether `v` may be a manifest value: one line, no `=`.
fn value_ok(v: &str) -> bool {
    !v.is_empty() && v.len() <= 1024 && !v.contains(['=', '\n', '\r', '\0'])
}

/// Whether `h` is a DNS name a companion may be allowed to reach.
fn valid_host(h: &str) -> bool {
    let labels: Vec<&str> = h.split('.').collect();
    h.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|l| {
            (1..=63).contains(&l.len())
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && !labels.last().is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()))
}

/// What an installed catalog app's manifest says, for an update.
#[derive(Clone, Debug)]
pub struct Installed {
    pub release: Release,
    pub access: Access,
    pub network: Vec<String>,
}

/// The catalog app `apps/<app>/` in `tree`: None if there is nothing
/// there, an error if there is something that isn't a catalog app.
pub fn installed(tree: &Path, app: &Name) -> Result<Option<Installed>, String> {
    let dir = tree.join("apps").join(app.as_str());
    if !dir.exists() {
        return Ok(None);
    }
    let m = match Manifest::read(&dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Manifest::default(),
        Err(e) => {
            return Err(format!("apps/{app} is in the tree, and its manifest can't be read ({e}): left as it is"));
        }
    };
    match m.catalog {
        Some(release) => Ok(Some(Installed { release, access: m.access, network: m.network })),
        None => Err(format!("apps/{app} is in the tree and isn't a catalog app: left as it is")),
    }
}

/// The catalog apps in `tree`, by directory, in order.
pub fn catalog_apps(tree: &Path) -> Vec<(Name, Installed)> {
    let mut out: Vec<(Name, Installed)> = std::fs::read_dir(tree.join("apps"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let app: Name = e.file_name().to_str()?.parse().ok()?;
            let i = installed(tree, &app).ok().flatten()?;
            Some((app, i))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// An app checked and ready to install, waiting on the owner.
pub struct Plan {
    pub spec: Spec,
    pub meta: Meta,
    pub wasm: Vec<u8>,
    pub companion: Option<Vec<u8>>,
    /// The attestation of the app's `.wasm` that verified.
    pub attestation: Verified,
    /// Its owners on crates.io (their logins), if crates.io said.
    pub owners: Option<Vec<String>>,
    /// Its downloads, all and recent, if crates.io said.
    pub downloads: Option<(u64, u64)>,
    /// The wamrc that will compile it, if any: else it runs interpreted.
    pub wamrc: Option<Wamrc>,
    /// What is installed now, for an update.
    pub previous: Option<Installed>,
}

/// What the owner said on the command line.
#[derive(Clone, Debug, Default)]
pub struct Approval {
    pub yes: bool,
    /// `--access WORDS`: its access words and its companion's hosts,
    /// comma-separated (`none` for nothing).
    pub access: Option<String>,
}

/// Fetches and checks `spec`, for `tree`: everything but the owner's
/// approval and the writing. Nothing is written.
pub fn prepare(http: &Http, spec: &Spec, tree: &Path, wamrc: Option<Wamrc>) -> Result<Plan, String> {
    let previous = installed(tree, spec.app())?;
    let cargo_toml = crate_toml(http, spec)?;
    let meta = Meta::parse(&cargo_toml, spec).map_err(|e| format!("{spec}: {e}"))?;
    can_run(&meta).map_err(|e| format!("{spec}: {e}"))?;
    for (what, m) in [("app", Some(&meta.app)), ("companion", meta.companion.as_ref())] {
        if let Some(m) = m {
            http.check_url(&m.url).map_err(|e| format!("{spec}: its wasm.{what}: {e}"))?;
        }
    }

    // Signed, or nothing of it is fetched.
    let attestation = attestation(http, &meta).map_err(|e| format!("{spec}: {e}"))?;

    // Its modules, each checked and kept.
    let fetch = |what: &str, m: &Module| -> Result<Vec<u8>, String> {
        let bytes = http.get_ok(&m.url, WASM_LIMIT).map_err(|e| format!("{spec}: its {what}: {e}"))?;
        if sha256(&bytes) != m.sha256 {
            return Err(format!("{spec}: its {what} isn't the one its Cargo.toml pins (sha256): refused"));
        }
        if !is_bytecode(&bytes) {
            return Err(format!("{spec}: its {what} isn't WebAssembly bytecode: refused"));
        }
        Ok(bytes)
    };
    let wasm = fetch("app .wasm", &meta.app)?;
    let companion = meta.companion.as_ref().map(|c| fetch("companion .wasm", c)).transpose()?;

    // What crates.io says of it: shown, never required.
    let (owners, downloads) = (owners(http, spec), downloads(http, spec));

    Ok(Plan { spec: spec.clone(), meta, wasm, companion, attestation, owners, downloads, wamrc, previous })
}

/// Whether this neochumbyd can run what `meta` has: a companion needs the
/// `wasm-companions` feature.
pub fn can_run(meta: &Meta) -> Result<(), String> {
    if meta.companion.is_some() && !crate::companion::WASM_COMPANIONS {
        return Err(format!("it has a companion, and {}", crate::companion::no_wasm_companions()));
    }
    Ok(())
}

/// Its owners on crates.io (their logins), if crates.io says.
pub fn owners(http: &Http, spec: &Spec) -> Option<Vec<String>> {
    let v = http.get_json(&format!("{}/v1/crates/{}/owners", http.sources.crates_api, spec.krate)).ok()?;
    Some(v["users"].as_array().into_iter().flatten().filter_map(|u| u["login"].as_str().map(str::to_string)).collect())
}

/// Its downloads, all and recent, if crates.io says.
pub fn downloads(http: &Http, spec: &Spec) -> Option<(u64, u64)> {
    let v = http.get_json(&format!("{}/v1/crates/{}", http.sources.crates_api, spec.krate)).ok()?;
    Some((v["crate"]["downloads"].as_u64()?, v["crate"]["recent_downloads"].as_u64().unwrap_or(0)))
}

/// Why a module isn't taken as signed.
#[derive(Debug)]
pub enum Unsigned {
    /// GitHub couldn't be asked, or didn't answer: asked again, it may.
    NoAnswer(String),
    /// It has no attestation, or none that verifies.
    Refused(String),
}

impl std::fmt::Display for Unsigned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unsigned::NoAnswer(e) => write!(f, "its signature couldn't be checked: {e}"),
            Unsigned::Refused(e) => write!(f, "it isn't signed: {e}"),
        }
    }
}

/// The attestation of `meta`'s app `.wasm`, if one of GitHub's for each of
/// its modules, its companion's too, verifies as built by a workflow of its
/// repository; else why it is refused.
pub fn attestation(http: &Http, meta: &Meta) -> Result<Verified, Unsigned> {
    let app = module_attestation(http, meta, "app .wasm", &meta.app)?;
    if let Some(c) = &meta.companion {
        module_attestation(http, meta, "companion .wasm", c)?;
    }
    Ok(app)
}

fn module_attestation(http: &Http, meta: &Meta, what: &str, m: &Module) -> Result<Verified, Unsigned> {
    let (owner, repo) = meta.github().ok_or_else(|| Unsigned::Refused("its repository isn't on GitHub".into()))?;
    let none = || Unsigned::Refused(format!("no attestation of its {what} in {}", meta.repository));
    let url = format!("{}/repos/{owner}/{repo}/attestations/sha256:{}", http.sources.github_api, m.sha256);
    let r = http.get(&url, JSON_LIMIT, None).map_err(Unsigned::NoAnswer)?;
    match r.status {
        200 => {}
        404 => return Err(none()),
        s => return Err(Unsigned::NoAnswer(format!("GitHub said HTTP {s}"))),
    }
    let v: serde_json::Value =
        serde_json::from_slice(&r.body).map_err(|e| Unsigned::NoAnswer(format!("GitHub's answer: {e}")))?;
    let expect = Expect { owner: &owner, repo: &repo, sha256: m.sha256 };
    let mut why = none();
    for a in v["attestations"].as_array().into_iter().flatten().take(16) {
        match sigstore::verify(&http.trust, &a["bundle"], &expect) {
            Ok(v) => return Ok(v),
            Err(e) => why = Unsigned::Refused(format!("the attestation of its {what} doesn't verify: {e}")),
        }
    }
    Err(why)
}

/// The Cargo.toml of `spec`'s `.crate`: the version must be in crates.io's
/// index and not yanked, and the `.crate` must be the one the index's
/// checksum names. Nothing in it is checked yet ([`Meta::parse`]).
pub fn crate_toml(http: &Http, spec: &Spec) -> Result<String, String> {
    let src = &http.sources;
    // The index: is this version there, and what is its checksum?
    let index_url = format!("{}{}", src.index, spec.index_path());
    let index = http.get_ok(&index_url, CRATE_LIMIT).map_err(|e| format!("{spec}: crates.io's index: {e}"))?;
    let entry = String::from_utf8_lossy(&index)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| {
            v["vers"].as_str() == Some(spec.version.as_str())
                && v["name"].as_str().is_some_and(|n| n.parse::<Krate>().as_ref() == Ok(&spec.krate))
        })
        .ok_or_else(|| format!("{spec}: no such version in crates.io's index"))?;
    if entry["yanked"].as_bool() == Some(true) {
        return Err(format!("{spec}: that version is yanked"));
    }
    let cksum = entry["cksum"].as_str().and_then(digest).ok_or_else(|| format!("{spec}: no checksum in the index"))?;

    // The crate, checked against it, and its Cargo.toml.
    let crate_url = format!("{}/{n}/{n}-{v}.crate", src.static_crates, n = spec.krate, v = spec.version);
    let krate = http.get_ok(&crate_url, CRATE_LIMIT)?;
    if sha256(&krate) != cksum {
        return Err(format!("{spec}: the .crate isn't the one crates.io's index records: refused"));
    }
    unpack_cargo_toml(&krate, spec)
}

/// The Cargo.toml in a `.crate` (`NAME-VERSION/Cargo.toml`), refusing one
/// that ships an `.aot`.
fn unpack_cargo_toml(krate: &[u8], spec: &Spec) -> Result<String, String> {
    let want = format!("{}-{}/Cargo.toml", spec.krate, spec.version);
    let gz = flate2::read::GzDecoder::new(krate).take(UNPACKED_LIMIT);
    let mut tar = tar::Archive::new(gz);
    let mut found = None;
    let bad = |e: std::io::Error| format!("{spec}: the .crate: {e}");
    for entry in tar.entries().map_err(bad)? {
        let mut entry = entry.map_err(bad)?;
        let path = entry.path().map_err(bad)?.to_string_lossy().into_owned();
        if path.to_ascii_lowercase().ends_with(".aot") {
            return Err(format!("{spec}: it ships {path}: compiled code is never taken from an author"));
        }
        if path == want {
            let mut s = String::new();
            entry.by_ref().take(1 << 20).read_to_string(&mut s).map_err(bad)?;
            found = Some(s);
        }
    }
    found.ok_or_else(|| format!("{spec}: the .crate has no {want}"))
}

/// Comma-separated words as a set; `none` is none.
pub fn set(s: &str) -> BTreeSet<String> {
    s.split(',').map(str::trim).filter(|w| !w.is_empty() && *w != "none").map(str::to_string).collect()
}

/// `w` as one word, comma-separated: `none` if it is empty.
pub fn words(w: &[String]) -> String {
    if w.is_empty() { "none".into() } else { w.join(",") }
}

impl Plan {
    /// The access words and hosts it asks for that the installed version
    /// wasn't granted: all of them for a new install.
    pub fn new_asks(&self) -> (Access, Vec<String>) {
        let (access, network) = (self.meta.access, &self.meta.network);
        match &self.previous {
            None => (access, network.clone()),
            Some(had) => new_asks((access, network), had),
        }
    }

    /// What it asks for: its access words, then its companion's hosts.
    pub fn asks(&self) -> Vec<String> {
        listed(self.meta.access, &self.meta.network)
    }

    /// The command that installs it without asking.
    pub fn command(&self) -> String {
        format!("neochumbyd install {} --yes --access {}", self.spec, words(&self.asks()))
    }

    /// What the owner is shown before anything is written.
    pub fn summary(&self) -> String {
        let m = &self.meta;
        let mut s = format!("{}  {} {}\n", m.title, self.spec.krate, self.spec.version);
        let publisher = match &self.owners {
            Some(o) if !o.is_empty() => o.join(", "),
            Some(_) => "no one listed".into(),
            None => "unknown (crates.io didn't say)".into(),
        };
        s += &format!("  published by  {publisher}, on crates.io\n");
        if let Some((all, recent)) = self.downloads {
            s += &format!("  downloads     {all} ({recent} in the last 90 days)\n");
        }
        s += &format!("  repository    {}\n", m.repository);
        s += &format!(
            "  build         signed: built by {} in that repository, logged with Sigstore\n",
            self.attestation.workflow
        );
        let none = |v: &[String]| if v.is_empty() { "none".to_string() } else { v.join(", ") };
        s += &format!("  access        {}\n", none(&listed(m.access, &[])));
        if m.companion.is_some() {
            s += &format!("  companion     yes, on this server; network: {}\n", none(&m.network));
        }
        let needs = match m.needs {
            Needs::Nothing => "never",
            Needs::Optional => "optional",
            Needs::Required => "required",
        };
        s += &format!("  neochumbyd    {needs}\n");
        s += &match &self.wamrc {
            Some(w) => format!("  runs          compiled (wamrc, WAMR {})\n", w.id),
            None => {
                "  runs          interpreted, slowly: no wamrc here to compile it (--wamrc or NEOCHUMBY_WAMRC)\n".into()
            }
        };
        if let Some(p) = &self.previous {
            let (access, hosts) = self.new_asks();
            s += &format!("  updates       {} (installed now)\n", p.release);
            if access.is_empty() && hosts.is_empty() {
                s += "                it asks for nothing more\n";
            } else {
                s += &format!("                it asks for more: {}\n", listed(access, &hosts).join(", "));
            }
        }
        s
    }

    /// Whether it asks for anything the installed version wasn't granted:
    /// always, for a new install.
    pub fn asks_more(&self) -> bool {
        let (access, hosts) = self.new_asks();
        self.previous.is_none() || !access.is_empty() || !hosts.is_empty()
    }

    /// Whether `a`, from the command line, approves it: `--yes`, and for a
    /// new install, or an update asking for more, `--access` naming exactly
    /// what it asks, its access words and its companion's hosts. Given,
    /// it must match even when not needed.
    pub fn approve(&self, a: &Approval) -> Result<(), String> {
        let refuse = |why: String| Err(format!("{why}; to approve it: {}", self.command()));
        if !a.yes {
            return refuse("not approved".into());
        }
        let asks: BTreeSet<String> = self.asks().into_iter().collect();
        match &a.access {
            Some(given) if set(given) != asks => {
                return refuse(format!("--access {given} isn't what it asks for ({})", words(&self.asks())));
            }
            None if self.asks_more() => {
                return refuse("--yes needs --access, naming the access and hosts it asks for".into());
            }
            _ => {}
        }
        Ok(())
    }

    /// Compiles it, if there is a wamrc (in `scratch`), and puts it in
    /// `tree` as apps/<app>/, in place of the version there: the
    /// directory. A wamrc that fails leaves it to the interpreter, with a
    /// line on stderr saying so.
    pub fn write(&self, tree: &Path, scratch: &Path) -> Result<PathBuf, String> {
        let aot = self.wamrc.as_ref().and_then(|w| match w.compile(&self.wasm, scratch) {
            Ok((aot, isolated)) => {
                if isolated == Some(false) {
                    eprintln!("neochumbyd: wamrc ran with the network (this kernel allows no user namespace)");
                }
                Some((aot, w.key(&self.wasm)))
            }
            Err(e) => {
                eprintln!("neochumbyd: {}: {e}; it will run interpreted, slowly", self.spec);
                None
            }
        });
        let apps = tree.join("apps");
        std::fs::create_dir_all(&apps).map_err(|e| format!("{}: {e}", apps.display()))?;
        let app = self.spec.app();
        let dest = apps.join(app.as_str());
        let tmp = apps.join(format!(".{app}.new-{}-{}", std::process::id(), super::unique()));
        let io = |e: std::io::Error| format!("{}: {e}", tmp.display());
        let r = (|| {
            std::fs::create_dir(&tmp).map_err(io)?;
            std::fs::write(tmp.join(APP_WASM), &self.wasm).map_err(io)?;
            if let Some(c) = &self.companion {
                std::fs::write(tmp.join(COMPANION_WASM), c).map_err(io)?;
            }
            let aot = match &aot {
                Some((bytes, key)) => {
                    std::fs::write(tmp.join(APP_AOT), bytes).map_err(io)?;
                    Some(compiled(key.clone(), bytes))
                }
                None => None,
            };
            std::fs::write(tmp.join(MANIFEST), self.meta.manifest(&self.spec, aot).to_string()).map_err(io)?;
            replace_dir(&tmp, &dest)
        })();
        if r.is_err() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        r.map(|()| dest)
    }
}

/// What a manifest says of [`APP_AOT`], whose contents are `bytes`.
pub fn compiled(key: String, bytes: &[u8]) -> Aot {
    Aot { file: APP_AOT.parse().expect("a file's name"), key, sha256: sha256(bytes) }
}

/// What of `asks` (access words and hosts) `had` wasn't granted.
pub fn new_asks(asks: (Access, &[String]), had: &Installed) -> (Access, Vec<String>) {
    let hosts = asks.1.iter().filter(|h| !had.network.contains(h)).cloned().collect();
    (asks.0.without(had.access), hosts)
}

/// Access words, then hosts, as people are shown them.
pub fn listed(access: Access, hosts: &[String]) -> Vec<String> {
    access.words().map(|w| w.to_string()).chain(hosts.iter().cloned()).collect()
}

/// Puts the directory `new` at `dest`, by rename: the one there before, if
/// any, is moved aside first and removed after.
fn replace_dir(new: &Path, dest: &Path) -> Result<(), String> {
    let io = |e: std::io::Error| format!("{}: {e}", dest.display());
    let old = dest.with_file_name(format!(
        ".{}.old-{}-{}",
        dest.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        super::unique()
    ));
    let had = dest.exists();
    if had {
        std::fs::rename(dest, &old).map_err(io)?;
    }
    if let Err(e) = std::fs::rename(new, dest) {
        if had {
            let _ = std::fs::rename(&old, dest);
        }
        return Err(io(e));
    }
    if had {
        let _ = std::fs::remove_dir_all(&old);
    }
    Ok(())
}

/// Removes the catalog app `app` from `tree`; any other is refused.
pub fn uninstall(tree: &Path, app: &str) -> Result<(), String> {
    let app: Name = app.parse().map_err(|_| format!("{app}: not an app's name"))?;
    if installed(tree, &app)?.is_none() {
        return Err(format!("no app {app} in the tree"));
    }
    let dir = tree.join("apps").join(app.as_str());
    let gone = tree.join("apps").join(format!(".{app}.gone-{}-{}", std::process::id(), super::unique()));
    std::fs::rename(&dir, &gone).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::remove_dir_all(&gone).map_err(|e| format!("{}: {e}", gone.display()))
}
