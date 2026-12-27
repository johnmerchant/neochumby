# Contributing to neochumby

Thanks for helping bring the original Chumby back. A few things make
changes easy to take.

## Ground rules

- **Rust** for everything we write. Third-party C (Doom's doomgeneric,
  Quake's engine, fetch's fastfetch, htop, procps, ncurses) is a git
  submodule, pinned to an
  upstream commit and left unchanged, and linked from a Rust crate. Where
  an app needs it to do otherwise, its `build.rs` builds that file with a
  function renamed, so that the app's own takes its place, and says why
  (`apps/quake/build.rs`). A change that can't be made that way goes in a
  fork, as a commit marked with a comment naming the app
  (`// neochumby-quake: ...`), and the submodule is pinned to that commit:
  no patch files applied at build time. WAMR is the exception: it comes
  from our fork of wamr-rust-sdk
  ([johnmerchant/wamr-rust-sdk](https://github.com/johnmerchant/wamr-rust-sdk)),
  pinned by commit in `crates/neochumby-wamr/Cargo.toml`, whose `wamr-sys`
  pins WAMR to a release and applies its `patches/` (in the project's
  format) to a copy of WAMR's source as it builds. `tools/tree` (and so `tools/stick`
  and `tools/deploy`) checks out the submodules of the apps it builds, so a
  clone without `--recurse-submodules` works there; `cargo` alone needs
  `git submodule update --init` first.
- **Patch files** (the kernels', under `dist/kernel/` and
  `tools/neochumby-kernel-sideloader/patches/`) are plain patches, applied with
  `patch -p1`, with a DEP-3-style header before the diff: `Description:`
  (the summary, then the explanation indented one space, `.` for an empty
  line), `Author:`, `Upstream-Status:` (`Inappropriate [AI generated
  code]` for ours, `Backport [commit]` with the original author for
  upstream's), `Signed-off-by:`, `Claude-Session:`, then `---`; not
  `git format-patch` output.
- **Comments say what the code does and why the rule is what it is**, not
  how it was debugged. One paragraph is usually enough.
- **Licences stay per crate.** Our crates are MIT. A crate that links GPL
  code says so in its `license` field and ships the upstream licence. Never
  commit game data, firmware images or anything from a Chumby's settings.
- **None of the Chumby's own software, anywhere.** No firmware, images or
  stock artwork in the repository, releases, CI or attachments, and the
  emulator never impersonates a real device: see
  [docs/legal.md](docs/legal.md).
- **Nothing starts remote access by itself.** SSH on a Chumby is turned on
  by its owner, from its settings.

## Unsafe code

The workspace denies `unsafe` code. Every raw system call lives in
`crates/neochumby-sys`, behind safe functions, each `unsafe` block with a
`// SAFETY:` comment saying why it holds; anything else needing one adds a
function there, and uses std instead wherever std does the job safely. The
games (Doom, Quake) and the terminal apps that link a C program (fetch, htop,
top, cmatrix, clock, bonsai) are allowed it as FFI to their C, and
`crates/neochumby-wamr` as FFI to WAMR, in its one module `runtime.rs`. We use libc
rather than rustix: the session's `check-set` still runs on the stock 2.6.16, where rustix
can't (it needs Linux 3.2), and its `ioctl` and `mmap` are `unsafe` too (see
neochumby-sys's documentation).

CI holds every crate to this: `tools/check-unsafe`, in the "Format, lint,
test" job. Each crate of ours, in the workspace or standalone (dev/, tools/),
denies `unsafe_code`, by `[lints] workspace = true` or its own `[lints.rust]`;
only the crates listed in `.github/unsafe-allowed` may allow it
(`#![allow(unsafe_code)]`), and no rustc flag or `--cap-lints` may relax it.
Those crates deny clippy's `undocumented_unsafe_blocks` and
`missing_safety_doc` too, so that every `unsafe` block and `unsafe impl` has
a `// SAFETY:` comment above it and every `unsafe fn` a `# Safety` section.
A crate that needs unsafe code of its own asks for it in the same pull
request, with a line in that file (its name, and why), which a code owner
approves. `python3 -I tools/check-unsafe` runs the check locally.

## Building and checking

From a clean clone, on macOS or Linux, nothing is built but our own code:
QEMU (qemu-chumby's) and the Chumby's Linux images (dist and classic) are
CI's, fetched and verified.

```sh
nix develop             # the tools (flake.nix); or install what dev/setup lists
dev/setup               # checks the tools, checks out the submodules, fetches QEMU and the images
cargo chumby            # the session and neochumby-home, for the Chumby
cargo neochumbyd        # the server, with wasm companions (--features wasm-companions)
tools/tree /tmp/tree doom quake airplay fetch htop top logs   # a whole tree, with apps
dev/emulate start /tmp/tree   # the tree on an emulated Chumby (Testing without a Chumby, below)
# the end-to-end scenarios as CI runs them
cargo build --release -p neochumbyd --features wasm-companions
E2E_SCENARIOS=boot dev/e2e /tmp/tree target/release/neochumbyd /tmp/e2e
```

Without Nix, the tools are: Rust with the
`armv5te-unknown-linux-musleabi`, `x86_64-unknown-linux-musl` and `wasm32-wasip1` targets
(`rustup target add ...`), zig 0.17 on PATH (the C compiler, linker and
musl: https://ziglang.org), CMake 3.21 or later (for fetch and WAMR), libclang (for WAMR's bindings), Python 3.9 or
later, and gh, logged in (`gh auth login`: dist/fetch
verifies CI's images' attestations with it). `dev/setup --check` says which
are missing and how to get them on this system. `git submodule update
--init` checks out the third-party C (Doom, Quake, fastfetch, htop, procps,
ncurses, and dev/wasmbench's CoreMark) and qemu-chumby, but not the 2.6.16 kernel (`update = none`), which
only the sideload module's build needs.

The server half (neochumbyd and companions) is built for x86_64 Linux by
default. `tools/tree --server-target aarch64-unknown-linux-musl` (64-bit
ARM Linux) or `--server-target host` (this machine, natively; a Mac, say)
builds companions for another, and `tools/deploy` picks the one its server
runs. A companion must build for all three: keep anything
platform-specific behind `cfg`, as neochumbyd does.

CI runs the same checks on every pull request (and builds the dist image
for stable; mainline weekly, or when a change is to it alone:
dist/README.md, "Mainline, weekly"). To run them yourself:
`cargo fmt --all --check`, `cargo clippy -- -D warnings` (on the host
crates and, with `--target armv5te-unknown-linux-musleabi`, on the Chumby's
crates), and `cargo test -p neochumby-proto -p neochumby-sync -p
neochumbyd`. CI also checks what the build takes in: `cargo deny check
bans licenses sources` (as `deny.toml` sets them) and `gitleaks git` over
every commit, on every run, and RustSec's advisories (`cargo deny check
advisories`) daily and whenever `Cargo.lock` or `deny.toml` changes. A new
dependency must pass `cargo deny`: a licence not yet allowed, or a source
other than crates.io, is added to `deny.toml` in the same pull request,
saying why.

neochumbyd's tests include one end to end on loopback
(`crates/neochumbyd/tests/server.rs`): a Chumby's key is registered, an
unknown one is refused, and server programs and a companion run sandboxed
where the system can, and check that they can't read neochumbyd's key or the
owner's token.
`neochumby-sys`'s tests check the sandbox itself; on Linux they need
Landlock, and in CI they fail without it.

One test needs root, as it changes uids: apps' programs under uids of
their own (`isolate::tests::as_root`, `--app-uids`). CI runs it with sudo.
On a Linux machine, run it as CI does, or as root in a container (rootless
podman will do), where it leaves nothing behind. Run as CI does, it leaves
a directory in `/tmp`, owned by made-up uids, to remove as root:

```sh
bin=$(cargo test -p neochumbyd --no-run --message-format=json |
  jq -r 'select(.profile.test and .target.kind == ["bin"]) | .executable')
sudo "$bin" --ignored --exact isolate::tests::as_root
```

Code that runs on the Chumby but needs no Chumby goes in a crate that also
builds on the host, so CI can test it there. `neochumby-sync` is one: its
tests run whole sync rounds over a real session on loopback, with a
temporary directory standing in for the stick. Its crash test
(`crash.rs`) cuts the power after every operation sync makes on the stick,
over a model of FAT on the Chumby's kernel, boots, and syncs again. Any
new operation on the stick goes through its `Disk` interface, so the
crash test sees it.

### On a Chumby

A paired Chumby can be worked on without SSH. Deploy a tree, sync it to the
stick and restart its session on that (`tools/deploy HOST [APP ...] --restart NAME`), read
what it and its apps wrote (`neochumbyd log NAME -f`) and capture its
screen (`neochumbyd shot NAME OUT.png`), all on the server. Everything
an app writes to stdout or stderr ends up in that log, so print what
you'd want to read there. The protocol is in `neochumby-proto`'s `dev`
module.

### With Claude Code (MCP)

`neochumbyd mcp` serves the same as an [MCP](https://modelcontextprotocol.io)
server on stdin and stdout, so Claude Code (or any MCP client) can read a
Chumby's log, restart it and look at its screen while you work on an app
together. Add it once, from your checkout, running it on the server over
SSH:

```sh
claude mcp add neochumby -- ssh -o BatchMode=yes HOST neochumbyd mcp
```

That adds it for you, in this project only (Claude Code's `local` scope),
and nothing is committed; `claude mcp list` or `/mcp` in Claude Code shows
it connected, with its tools and what each does. The SSH user needs what
the `neochumbyd` command does on that server, usually membership of its
group.

A loop that works well: deploy (`tools/deploy HOST APP --restart NAME`),
then ask Claude to read the log and look at the screen and say what's
wrong. Making a stick stays with a person (`tools/stick --pair`), and
so does turning on remote input (`dev=on`): don't let a tool do that for
you.

To drive it as a scenario drives the emulator, turn on input for it
first: `neochumbyd set NAME dev=on` (and `dev=` to turn it off again). It
is off by default, and both neochumbyd and the Chumby refuse input
without it: pairing a stick lets its server see its log and its screen,
not use it, until its owner says so. Then:

- `neochumbyd tap NAME X Y [--hold MS]` touches the screen at (X, Y), in
  pixels (0-319, 0-239), for MS milliseconds (100 by default, at most
  10000), then lets go. It's written to the touchscreen's input device,
  through the Chumby's own calibration, so every reader sees it as a
  finger: the app in front, and the escape hatch (`tap NAME 10 10 --hold
  3500` ends the app in front).
- `neochumbyd button NAME press|release|tap` puts the top button down, up,
  or down and up again 300 ms later. It goes where a real press goes: a
  `button` line to the start app, or back to the start app with
  `NEOCHUMBY_REASON=button`. **Except to an app with `button = true`**:
  such an app reads the button itself, so a press from neochumbyd can't
  reach it, and the command says so. A scenario that needs the button in a
  game (FIRE in Doom) can't be run on a Chumby this way.

Each command returns once the Chumby has done it (a tap, once it has let
go), or fails with why not, or after 15 seconds if the Chumby isn't
connected. One at a time per Chumby. A press is let go, and a touch
lifted, if the link drops.

## Testing without a Chumby: dev/emulate

All emulation happens through qemu-chumby (the submodule
`emu/qemu/qemu-chumby`): QEMU's `chumby-classic` machine, the whole
Chumby, run and driven by its `chumby-machine` runner. `dev/emulate` is
neochumby's side of it: it puts a tree on a USB stick image, laid out as
`tools/stick` lays one out, boots one of two profiles with the stick in
the machine's USB port, and drives the result with the commands the
scenarios use. It needs Python 3.9+ and QEMU with the machine. No root,
no VM: it runs natively on Linux and macOS.

QEMU and the dist image come by themselves. When `start`
(or `dev/e2e`, once, before its scenarios) needs one that's missing, or
was made from other inputs than the checkout's now, it fetches CI's
prebuilt build and verifies it: QEMU by the qemu-chumby commit pinned here
(`emu/qemu/fetch`), the image by its inputs commit and kernel
(`dist/fetch`). If there's none, or it can't be verified
or doesn't run here (the inputs have local changes, `gh` isn't logged in,
CI hasn't published it, no network), it says why in one line and builds
from source instead (`emu/qemu/build`, which needs qemu-chumby's README's
build dependencies; `dist/build`, which needs a
container runtime). What it made, and from what, is recorded beside it, so
the next `start` uses it as it is. One you made yourself, or give
(`--kernel`, `$QEMU`, `--qemu`), is used as it is. `--build`
(`NEOCHUMBY_BUILD=1`) builds from source, never fetching; `--no-fetch`
(`NEOCHUMBY_NO_FETCH=1`) builds without trying to fetch; `dev/emulate
prepare` does just this part.

| Profile | What boots | Needs |
| --- | --- | --- |
| `dist` (default) | neochumby's Linux 7 with our own userspace: its `/init` mounts the stick and runs its hook | `build/sideload-dist`, fetched or built by itself (or `NEOCHUMBY_EMU_DIST_KERNEL`); `NEOCHUMBY_DIST_KERNEL=mainline` for that kernel track (`build/sideload-dist-mainline`; CI builds mainline weekly, so that may be its newest build, not this checkout's) |
| `stock` | The Chumby's own firmware, unmodified: the stock boot mounts the stick on `/mnt/usb` and runs its hook, which hands over to Linux 7. For that handoff alone (`dev/emulate-stock`) | Your own flash backup: `NEOCHUMBY_EMU_KERNEL`, `_NAND` (from qemu-chumby's `chumby-image`) and `_PSP` (a factory-like settings directory). Local only, never in CI or an attachment (`docs/legal.md`) |

`--profile NAME` or `NEOCHUMBY_EMU_PROFILE` picks one. Your own settings,
such as where your firmware is, can go in `~/.config/neochumby/env.local`,
shared by every checkout, or in `.env.local` at the top of a checkout
(git ignores it), which wins over it. Without a profile's images or QEMU, `start` and
the scenarios exit 77, skipped (the stock profile's images are yours and
never fetched; for dist, when neither fetching nor building works
here).

```sh
tools/tree /tmp/tree doom
dev/emulate start /tmp/tree          # the dist profile, the tree on a stick
dev/emulate log -f                   # the console, with the session's log
dev/emulate shot home.png
dev/emulate tap 160 102              # the second row of the home screen
dev/emulate tap 5 5 --hold 3500      # the corner hold
dev/emulate button press             # the top button
dev/emulate exec /mnt/usb/neochumby/neochumby sensors   # on the console (dist, classic)
dev/emulate stop
```

- **The stick** is a FAT image in the emulator's directory, made afresh
  at each `start`. Its `userhook2` is `dev/emulate-userhook2`, which puts
  the settings and `--bind` directories in place, copies the session's log
  to the console and runs `boot/userhook2`, unchanged; the
  session's end is that hook's `neochumby exited: N`. `dev/emulate mkstick
  IMG TREE` makes one to keep, and `start --stick IMG` boots it as it is,
  written as the Chumby writes it.
- **Settings:** `start --psp DIR` adds DIR's files to `/psp`: on stock, in
  the settings partition of a copy of your NAND image (yours is never
  written); on dist, through the stick, standing in for the handoff. Its
  `neochumby.conf`, `.key` and `.settings` go in the stick's `neochumby/state`,
  as `tools/stick --pair` puts them. The dist profile boots the image directly,
  with no stock stage: it runs the Linux 7 half of `boot/userhook2`, never its
  stock half. Only the stock profile (`dev/emulate-stock`), or a real Chumby,
  runs that.
- **Pictures and the like:** `start --bind DIR:/tmp/pictures` puts a host
  directory on the stick and links it there. `dev/emulate compare RAW ...`
  says which 320x240 RGB565 picture the screen is most like.
- **Its directory** is `neochumby-emulate-UID-PROFILE` in the temporary
  directory, or `--state DIR`: the stick, the NAND copy, the console's log
  and chumby-machine's sockets.
- **No network.** The emulated Chumby never has one (QEMU runs with `-nic
  none`). `start --server SOCK` joins its second UART (ttymxc1) to SOCK, a
  neochumbyd's `--listen-unix` socket; with a conf saying `server=serial`, the
  session then reaches neochumbyd over that line, with the same TLS sessions as
  over TCP (neochumby-proto's `mux`). What the stick keeps goes on to the next
  `start TREE` (`dev/emulate kept` copies it out), and `--psp` starts afresh;
  `start --stick IMG` boots a stick exactly as it is.

`python3 dev/test_emulate.py` (CI runs it) checks the images dev/emulate
makes and its whole control path against a stub QEMU, without firmware.

### Scenarios

`dev/e2e TREE NEOCHUMBYD OUT` runs them all on the profile and writes a
summary to attach to a pull request; `E2E_SCENARIOS` picks some. What
passes where, so far:

| Scenario | dist | Why not |
| --- | --- | --- |
| `boot` | passes (CI) | |
| `touched` | passes (CI) | |
| `smoke` | passes (CI) | |
| `transitions` | passes (CI) | the emulator's window, not a Chumby's: how smoothly it plays there is unmeasured |
| `stock` | skipped | the sideload from the stock firmware: the stock profile only, local |
| `link`, `pairing`, `powercut` | CI's link job | on every push to main and on pull requests touching what they cover (a round over the line takes minutes) |

The session still opens `/dev/accel`, where the image offers IIO, so `neochumby
sensors` has no accelerometer there yet.

**boot** (`dev/emulate-boot TREE OUT`): the boot runs the stick's hook,
the hook runs the session from the stick, and home opens and draws, until
its screen settles.

**touched** (`dev/emulate-touched TREE OUT`; the dist profile only): Linux 7
starts as the stock firmware's handoff leaves things, with the screen touched
from before it does, and the boot still opens home.

**smoke** (`dev/emulate-smoke TREE OUT`, a tree with doom): home draws, a
tap on DOOM opens Doom (without game data it says so and exits, and home
comes back), the corner hold restarts home, the top button reaches the
session when it holds it, and `neochumby sensors` on the console sees a
touch.

**transitions** (`dev/emulate-transitions TREE OUT`, a tree with transitions
and clock; skipped otherwise): every effect plays between text-mode apps and the
live app shows after it; the LCD window is off after the boot and after each,
when the program crashes, the session is killed, or a holder stops writing;
the program runs as a user of its own, off the network;
the kernel refuses a window it can't have, or one over another depth. With
`NEOCHUMBY_EMU_HANDOFF=1`, on a QEMU with `handoff=on`, the machine hands over
with the window on.

**stock** (`dev/emulate-stock TREE OUT`, a tree from `tools/tree --sideload
DIR`; the stock profile only): the stock boot runs the hook, the hook loads the
module from the stick and jumps, and Linux 7 comes up and opens home.

**link** (`dev/emulate-link TREE NEOCHUMBYD OUT`): a neochumbyd here, at the
other end of the emulated Chumby's serial line. A stick made paired is
neochumbyd's at once: it has the Chumby's log and its screen over the developer
link, and `neochumbyd sync` fills set a of its stick. The power is cut the moment
the round says set a is live, and the stick as the cut left it boots set a. Then
deploys, timed: the tree changes, `sync` brings it, `restart` runs the new set;
a sync that would write the set running exits 3.

**Pairing** (`dev/emulate-pairing TREE NEOCHUMBYD OUT`). A stick made paired
connects at once and syncs. The power is cut, and the next boot, from the stick
as the cut left it, has the same key and is still neochumbyd's Chumby. A key
neochumbyd doesn't have is refused and registers nothing; another key under the
same name goes in only with `--replace`; once forgotten, the Chumby is turned
away. It runs over the serial line, as link does.

**A power cut during a sync round** (`dev/emulate-powercut TREE NEOCHUMBYD
OUT`; over the serial line, as pairing). A stick made paired syncs its tree
from neochumbyd, then the Chumby boots
through the hook while a second round writes the other set, and
`dev/emulate powercut OUT.img` cuts the power: the machine stopped where it
is, the stick image copied as it stands, QEMU killed. Booting that copy,
the log must show the hook running a complete set, `check-set` agreeing,
and the next round making the new set live, which one more boot runs. With
`--device` the person beside the Chumby is asked to pull the plug. (Every
cut point of a round, on the host, is neochumby-sync's own crash test.)

**The wasm runner's hostile modules** (`dev/emulate-wasm TREE OUT`, a tree
with `neochumby-wasm` and the suite's modules staged into it by
`NEOCHUMBY_WASM_STAGE=TREE cargo test -p neochumby-wasm --test hostile`).
Each module of the suite is run on the console with the tree's runner, on
the profile's own kernel: an import not granted, compiled code passed off
as bytecode and a catalog app asking for `system` are refused before they
run; out-of-bounds accesses trap; a forged `.aot` is passed over; memory
stops at its cap; a runaway loop runs until it is killed. With seccomp
the runner locks itself down and a forbidden call kills it. It uses
`dev/emulate exec`, so it runs on the dist profile, not on a real Chumby.

### A real Chumby: --device NAME

The same scenarios run on a real Chumby, paired with a neochumbyd and set
`dev=on` (`neochumbyd set NAME dev=on`, which allows remote input), over
its developer link: `NEOCHUMBY_EMU_DEVICE=NAME dev/emulate-smoke /tmp/tree
/tmp/smoke`, with `NEOCHUMBY_EMU_HOST=HOST` when neochumbyd runs elsewhere
(over ssh; its state in `NEOCHUMBYD_DIR`). `start` installs the tree there
(`tools/deploy --tree`), syncs and restarts the Chumby; `log` is its log from then
on; `shot`, `tap` and `button` are neochumbyd's (`neochumbyd tap` and
`button`; an older neochumbyd without them skips those steps). A remote
press goes where a real one would, so it can't reach an app that reads the
switch itself (`button = true`, Doom's FIRE): a scenario needing that skips
on a device. Steps that need hands, like pulling the power, are
`dev/emulate prompt` lines, shown only with `--device`.

So that one scenario holds on every backend, it asserts on lines the
session and apps log on purpose, compares only our own screens (with what
changes masked), scales its waits by `dev/emulate scale`, and exits 77,
skipped, where a backend can't do a step.

What the emulator can't catch is what real devices are for:

- **Real input.** Taps are clean: no echo after a release, no brief releases
  during a hold, and the button never bounces.
- **Real USB and flash.** The stick is a file: a slow stick, one pulled
  out, and what a stick does with a write when the power goes aren't
  reproduced.
- **Speed.** QEMU's ARM926 isn't a 266 MHz one, so frame rates and CPU
  load mean little.
- **The network.** The emulated Chumby has none.

## Writing an app

An app is a crate named `neochumby-<name>`. It lives in this repository
under `apps/<name>/`, or in its own repository with the crate at the root,
where it is added to a tree from its git URL or from crates.io
(`tools/tree OUT git+https://github.com/you/neochumby-weather#REV`).
cargo-deny sees only this repository's `Cargo.lock`, so an app
`tools/tree` fetches from git or crates.io, and what it depends on, isn't
checked for licences or advisories: pin it (a full commit id, a version),
and read what you pin. Its `Cargo.toml` says what it is:

```toml
[package]
name = "neochumby-weather"
# ...

[dependencies]
neochumby = { git = "https://github.com/johnmerchant/neochumby" }

[package.metadata.neochumby]
title = "WEATHER"                    # listed in app lists
exec = "neochumby-weather"           # runs in front when the app is opened
color = "4a90d9"                    # optional; `colour` works too
service = "neochumby-weather-sync"   # optional: runs in the background
companion = "neochumby-weather-companion"   # optional: its server half
server = "neochumby-weather-web"     # optional: once on the server
listen = [8080]                      # optional: the ports `server` may bind
neochumbyd = "optional"              # "required" | "optional" | absent
start = true                         # optional: it may be the start app
interrupt = false                    # optional: no service replaces it (games)
button = true                        # optional: it gets the top button (games)
access = ["system"]                  # optional: what it reaches beyond its jail
player = true                        # optional: a player (below)
font = "spleen-8x16"                 # optional, text mode: its terminal's font
tap = "q"                            # optional, text mode: what a tap types
frontend = "airplay"                 # optional: it shows another app (below)
transition = "neochumby-x-wipe"      # optional: animates switches between apps
```

`tools/tree` checks the table and writes the tree's `manifest` from it
(`neochumby-manifest`), in the one format every reader shares
(`neochumby_proto::manifest`): a key or a word that isn't in it is refused,
and the Chumby leaves out an app whose manifest it can't read. An app with a `companion` must also say
`neochumbyd = "required"` or `"optional"`: it is never inferred. A
`files/` directory beside `Cargo.toml`, optional, is copied into the app's
directory as it is (icons, configuration). An app in its own repository
may keep third-party source in submodules: `tools/tree` checks them out
for a `git+` app (in `~/.cache/neochumby/app-sources`), and a crate
published to crates.io carries their files in its package.

Binaries named by `exec` and `service` are built for the Chumby
(`armv5te-unknown-linux-musleabi`), and a `companion` and a `server` for
the server. An app may be only a server program. Depend
on the `neochumby` crate for the screen (`fb`), touch, squeeze and
accelerometer (`input`), the manifest and settings (`apps`, `conf`),
crash reports (`debug`) and the request pipe (`session`). A program
written for a terminal needs none of that: it runs in text mode (below),
as `apps/htop` and `apps/top` do. A C program that uses curses depends on
`neochumby-ncurses` and builds against `DEP_NCURSESW_INCLUDE`
(`apps/htop/build.rs`). The screen
is 320x240 RGB565, so prerender what you can, and keep in mind that the CPU
is a 266 MHz ARM926 with no FPU.

### Text mode

An app's `exec` runs in **text mode** unless its `access` lists `fb`.
Text mode is the default, and what a program written for a terminal wants:

- **Its stdin and stdout are a terminal** of its own, a pseudo-terminal
  with `TERM=linux`, as many characters as its font fits on the screen
  (64x30 in Spleen 5x8). Its stderr is the session's log, as every app's
  is. It has no framebuffer and no touchscreen device of its own.
- **The session shows it.** The session passes its output to the kernel's console, tty1, for
  the kernel to draw: the font is loaded there (BusyBox's `loadfont`) and
  the colours go in its palette (`ESC ] P`). The app never holds the screen. A font
  of an app's own taller or wider than 32 pixels, which the console can't take,
  is logged, and the default used. The console has only 16 colours, so a
  scheme's background and foreground take colours 0 and 7.
- **Touches arrive on its stdin** as xterm's mouse reports, the left
  button, once the program asks for them (curses' `mousemask` does) with
  DECSET 9, 1000, 1002 or 1003, in the encoding it asked for. With 1006,
  SGR's: `ESC [ < 0 ; COL ; ROW M` as the finger goes down, `ESC [ < 32 ;
  COL ; ROW M` as it moves to another character (1002 and 1003 only), and
  `ESC [ < 0 ; COL ; ROW m` as it lifts, COL and ROW counted from 1.
  Without 1006, X10's: `ESC [ M` then three bytes, 32 plus the button (0
  down, 32 moved, 3 up), 32 plus COL and 32 plus ROW. curses' `linux`
  entry asks for X10's; a program of your own should ask for SGR's. Before
  the program asks for the mouse, a tap types the manifest's **`tap`**
  instead (`"q"` quits top; `"\n"` ends a read in line mode, as fetch
  waits), or nothing without one. A USB keyboard on a dist image types
  into it as well.
- **Its font** is the manifest's **`font`**: `spleen-5x8` (the default),
  `spleen-6x12`, `spleen-8x16`, `spleen-12x24` or `spleen-16x32` (Spleen 2.2.0, `crates/neochumby/fonts`, BSD-2-Clause), or
  a PSF file (`.psf`, `.psfu`) in the app's directory, from `files/`. The
  owner's `font=` setting overrides it for every app.
- **Its colours** are the owner's (`colors=` in the settings): GitHub Dark
  unless they choose otherwise (README, "Apps").

It ends as any app does, and the terminal closes with it and with
whatever it started. An app with `fb` can still show a program on a
terminal of its own with `neochumby::term::run` (it then needs `touch` and
`terminal` too).

### The app contract

The session (`neochumby`) runs one app at a time in front, full-screen.
Every app is opened the same way, whoever asked for it.

**When your app is opened**, the session runs its `exec`:
- jailed, as below, in the app's directory in the tree, in a process group
  of its own;
- with `NEOCHUMBY_ROOT` (the tree) and `HOME=/tmp`. The tree is read-only;
  `/tmp` is your app's own;
- with `NEOCHUMBY_SESSION=<fd>`, its request pipe to the session (below);
- with `NEOCHUMBY_COMPANION=<fd>` if it has a companion (below);
- with `NEOCHUMBY_REASON` when the session has a reason to give: `button`
  when the top button opened it. Ignore values you don't know;
- with `NEOCHUMBY_NAME`, the Chumby's name as its neochumbyd knows it
  (`neochumby::session::name()`);
- with `NEOCHUMBY_STICK_FREE_KIB`, the free space on the stick in KiB as
  your app started, when there's a stick (`session::stick_free_kib()`);
- with `NEOCHUMBY_STORAGE`, your app's lasting directory, when its
  `access` lists `storage` (below);
- with `NEOCHUMBY_PLAYER` naming this Chumby's default player, when it
  has one (below);
- with `NEOCHUMBY_FRONTEND` or `NEOCHUMBY_CLIENTS` for a frontend the
  owner approved, and for the app it shows (Frontends, below);
- in text mode, with a terminal as its stdin and stdout (above); with `fb`,
  owning the screen until it exits. What's on the screen when it starts is
  whatever was there: draw all of it;
- with `touch`, sharing the touchscreen: every reader gets every touch.
  The session watches the top-left corner for the escape hatch, whatever
  the mode;
- **the top button** only with `button = true`. The session keeps it. An app with
  `button = true` is handed the open file as `NEOCHUMBY_BUTTON=<fd>`, and
  `neochumby::input::Squeeze::open` picks it up. A read returns the level
  now, so act on a 0 → 1 change.

**To leave**, your app exits. Then the session opens the start app again,
and ends anything your app left running in its process group (SIGTERM,
then SIGKILL 200 ms later), so nothing you started keeps the screen, the
speaker or the button.
- **To open another app**, write `open <app>` (the app's name, its
  directory under `apps/`) to the request pipe, then exit. The session runs
  that app next.
- Lines end in `\n`. Each end ignores lines it doesn't know, and the
  session ignores an `open` for an app that isn't here or can't run. The
  last request before you exit counts.
- After a request, exit within 5 seconds. Otherwise the session ends your
  app: SIGTERM to its process group, then SIGKILL 2 seconds later.
- **The escape hatch:** holding the top-left corner for 3 seconds ends
  your app the same way, whatever it is doing, and opens `neochumby-home`.
  So handle SIGTERM by exiting promptly, and expect anything you started to
  be ended with you.
- **The top button:** unless your app says `button = true`, a press ends
  it the same way and opens the start app with `NEOCHUMBY_REASON=button`.
  If your app is the start app, it gets a
  `button` line on its pipe instead (below). There's no hold gesture: games hold the button
  to fire, and the corner hold is the way out of anything.
- **A service** may end your app the same way, to open another: any
  service over the start app, only the start app's over other apps (an
  alarm, say). Declare `interrupt = false` if your app mustn't be ended
  like that: games do.

In Rust:

```rust
use neochumby::session::Pipe;

if let Some(mut pipe) = Pipe::from_env() {
    let _ = pipe.open("doom");
}
std::process::exit(0);
```

`Pipe::from_env()` is None when the app wasn't started by the session (run
by hand).

**The jail.** The session runs as root; your app doesn't. Its `exec` and
its `service` run as a user of their own (one uid per app, from 20000), in
a private mount namespace, chrooted into a small tmpfs that holds:
- your app's directory from the tree, at the same path, read-only;
- `/tmp`, your app's own (4 MB, `nosuid,nodev,noexec`), which is `HOME`;
- `/dev/null`, `zero`, `random` and `urandom`;
- what its `access` lists, and nothing else:

| `access` | what your app gets |
|---|---|
| `fb` | `/dev/fb0`, for its `exec` only, never its `service`, in place of a terminal: it draws the screen itself |
| `touch` | the touchscreen and its calibration (`/psp/ts_settings`, read-only), likewise. A text-mode app gets touches on its stdin without it |
| `speaker` | `/dev/dsp`, and the speaker's handover (`neochumby::audio`). The mute and the volume are the session's: `audio` asks for them over the request pipe |
| `accel` | the accelerometer |
| `system` | `/proc`, `/sys` and `/etc` |
| `network` | `/etc/resolv.conf` and `/etc/hosts`; and internet sockets (below) |
| `terminal` | `/dev/ptmx` and `/dev/pts`, for a pseudo-terminal (`neochumby::term`) |
| `storage` | a directory of its own, named by `NEOCHUMBY_STORAGE`, lasting across boots, shared by its `exec` and `service`, `nosuid,nodev,noexec` (below) |
| `logs` | the Chumby's logs, read-only, each at its own path: the session's (`/tmp/neochumby.log`), `/tmp`'s other `*.log` and `/var/log`'s files, as they are when it starts (plain files only). The kernel's ring needs no access: `neochumby_sys::klog` |
| `root` | no jail: it runs as root, as the session does. Listed alone, or with `fb` for an app that draws the screen itself: without `fb`, a root app runs in text mode too |

It may have 64 processes and 256 open files, and dumps no core. Its users
can't signal or trace each other, or root, can't read the Chumby's key or
see its stick, and can keep nothing across a reboot but its own `storage`.

**Storage.** With `storage`, your app has a directory in RAM, named by
`NEOCHUMBY_STORAGE` (the same path in the jail and out), that the session copies
to the stick's `neochumby/state/apps/<name>/` every 30 seconds and as it ends,
and back as the app first starts each boot: so a power cut can lose the last 30
seconds. FAT has no owners, so it can't be on the stick itself. Its `exec` and its `service` share it: they run as the
same uid. Keep settings there, such as a station or a volume; anything
else belongs in `/tmp`.
- The session makes it as either starts, mode 0700, and gives it and
  everything in it to your app's uid. Uids follow the apps' order in the
  tree, so they can change between boots.
- It may hold **64 KiB**: each file, directory or link counts its size
  rounded up to 512 bytes, and at least 512. Names FAT can't hold aren't kept.
- The kernel has no quotas, so the session measures every 2 seconds. An
  app over its limit is ended, `exec` or `service`, as for the network.
  One already over as the session started may stay that size, to tidy up,
  but not grow. Write small files, and replace them whole (write a new
  one, then rename it over the old).
- It's `nosuid,nodev,noexec`, as `/tmp` is: nothing your app writes there
  runs. The jail remounts its bind of the directory so. A kernel that can't leaves it executable,
  and the session says so once.

**Playing a stream.** A stream player (`/usr/bin/btplay` and its daemon,
which the image hasn't got yet) can't run in a jail. An app with `speaker` may ask the session to run it, and
carry on:
- `play <url>` plays an `http://` stream (no TLS) of at most 200 bytes.
  It may hold only the characters a URL may hold unescaped
  (`neochumby::session::StreamUrl`). The session runs `/usr/bin/btplay
  --start-daemon <url>` as root, with the URL as one argument and no
  shell. A line that isn't such a URL is ignored, like any unknown line.
- `play off` stops your app's stream (`btplay --passthru=stop`).

The player plays one stream, so a newer `play` from any app replaces
yours. The session also stops your stream:
- when the `exec` or `service` that asked ends;
- when another process takes the speaker (the handover in
  `neochumby::audio`: the newest player wins). So take the speaker with
  `audio::Unmuted` first, then `play`, and `play off` when asked to yield.
  A stream played without the speaker plays muted, and the session leaves
  it;
- as the session ends.

**The backlight.** Only root may set it. The start app and its service
may write `brightness <n>` (0, off, to 65535, full), and carry on. The
session writes the first `/sys/class/backlight` device, scaled to its
`max_brightness`, and puts back the level the Chumby booted with as it ends.
From any other app it's refused and logged.

In Rust: `Pipe::play(Some(url))`, `Pipe::play(None)` and
`Pipe::brightness(n)`.

**Your binaries.** Each `exec` and `service` must be a static ARM ELF,
but if your crate links
neochumby-ncurses, `tools/tree` links it dynamically against the tree's
own musl and ncurses (in its `lib/`, from `tools/linux-libs`), and its
jail has them at `/lib`. Before it starts one, the session refuses a file
with a `PT_LOAD` below `0x1000` (page zero), a `PT_INTERP` (any but `/lib/ld-musl-arm.so.1`), or a non-ARM ELF, and it checks
every executable file in your app's directory the same way. Page zero is where
the ARM `mmap` check doesn't reach the ELF loader. Put helper programs in
the app's directory, not in `/tmp`: `/tmp`, `storage` and the speaker
handover are `noexec`.

**The network.** The session doesn't take the network away from a process.
Instead, once a second, the session looks for internet sockets in
`/proc/net`, which lists each socket with its owner's uid. If it finds one
owned by an app whose `access` doesn't list `network`, it ends the app,
`exec` or `service`, as if it had crashed. Unix sockets aren't counted.
Ask for `network` if your app opens a socket at all, even briefly: an
unlisted one is found sooner or later.

List only what your app uses. `neochumby-manifest` (run by `tools/tree`)
refuses words it doesn't know. `root` is for `home`, which lists the tree and
reads the network's name. Under `dev/emulate`, which can't mount or
chroot, every app runs unjailed, as root.

**Start apps.** The start app is the one a Chumby opens at boot and comes
back to. The owner picks it (`start=<app>`), and it defaults to
`neochumby-home`. Declaring `start = true` lets your app be picked, and
promises:
- it **opens other apps** through the request pipe;
- it offers the owner's settings, or at least points to where they are;
- it handles **the top button**, for example by showing its own main
  screen. A press while it's in front arrives as a `button` line on its
  pipe (read it with `Pipe::receive` and `Notice::parse`, without waiting).
  If the line can't be written (the pipe is closed or full), the session
  opens the start app again with `NEOCHUMBY_REASON=button`, as it does
  after a press over any other app;
- it **doesn't say `button = true`**, so a press always lands somewhere
  useful. The session refuses a start app that does;
- it **keeps running**. If it exits without asking for anything five times
  within a minute, the session makes `neochumby-home` the start app
  instead.

Without `start = true`, the session refuses the app as the start app and
uses `neochumby-home`, so a Chumby can't be left stuck in a game.

**Players.** A player is an app that keeps playing (internet radio,
music, podcasts) and that the start app can pause and resume. A Chumby
has a default player, which a start app's MUSIC button opens and its MUTE
button pauses. The owner picks it
(`player=<app>`, set like `start`); otherwise it's `somafm` if that's in the
tree, else the first player by name, else there's none. Declaring
`player = true` lets your app be picked, and promises:
- it has an `exec`, which plays or shows what's playing, and lists
  `speaker` (or `root`) in its `access` (`neochumby-manifest` refuses
  `player` without them);
- its **service** plays on after the `exec` exits, and acts on two lines
  from the session: `pause` (stop playing, ready to resume) and `resume`
  (play again). It ignores lines it doesn't know, as every service does.

The session resolves the default as it starts, as it does the start app: a
name that isn't a player here is refused, and the reason logged. It
sets `NEOCHUMBY_PLAYER=<app>` for everything it runs, and leaves it out when
there's no player, so a start app can grey out its MUSIC button. A
changed `player=` applies at the next session start, as `start=` does.

A start app, and its service, may also write these to the request pipe,
and carry on (they aren't followed by an exit):
- `player pause`, `player resume`: the session tells the default player's
  service `pause` or `resume`;
- `player toggle`: `pause` if the session last told it `resume` (or nothing
  yet: it starts as playing), else `resume`.

From any other app or service, `player` is refused and logged. A line
that can't be passed on (no player, no service running, or its pipe
full) is dropped and logged.

In Rust:

```rust
use neochumby::session::{self, Pipe, Player};

let mut pipe = Pipe::from_env();
// MUSIC: open the default player, if there is one, then exit.
if let (Some(app), Some(p)) = (session::player(), pipe.as_mut()) {
    let _ = p.open(&app);
}
// MUTE, from a start app: pause or resume it, and carry on.
if let Some(p) = pipe.as_mut() {
    let _ = p.player(Player::Toggle);
}
// In the player's service: Notice::Pause and Notice::Resume.
```

### Transitions

An app may animate the switch from one app to the next: `transition` names a
binary of its own, and a Chumby plays it when its settings say
`transition=<app>` (set like `player`; unset, there's no animation). As one
app leaves, the session copies the screen into the LCD controller's overlay
(`/dev/fb1`, the graphic window) and turns it on, opaque, opens the next app
beneath it, and waits for that app's screen to settle. Then it runs your binary:
- jailed as your app's user, with none of its `access`, no network, and
  nothing beyond its own directory and `/tmp`
  (not the screen: the session does what you write);
- with `NEOCHUMBY_FROM` and `NEOCHUMBY_TO` naming the two apps, and
  `NEOCHUMBY_EFFECT` if `transition_effect=` is set;
- with two pictures on stdin, the screen as the first app left it and as
  the second has drawn it, each 320x240 RGB565, little-endian, line after
  line (153,600 bytes), then end of file;
- doing what you write to stdout as it arrives, so pace it yourself, by the
  clock: the Chumby may not keep up.

What you write is records (`neochumby_sys::overlay` reads and writes them):

| Record | Does |
| --- | --- |
| `F`, 153,600 bytes | the whole overlay |
| `R` x y w h colour (u16s) | fills a rectangle of the overlay |
| `P` x y w h (u16s) start (u32) | moves the window, showing the overlay from pixel `start` |
| `A` alpha (u8) | the window's alpha, 255 opaque |
| `K` on (u8) | pixels of `overlay::KEY` (0x606C) see-through |
| `S` | shows `P`, `A` and `K` so far, together; that's a frame |

Under the window the new app runs live: alpha, place and key cost next to
nothing, so prefer them to whole frames. The controller can't clip: the window
lies on the screen, its width is a multiple of 16 and neither width nor height
is 0 (the i.MX21's manual, 26.2.19 and 26.2.22), so to leave by the left or
top it shrinks, with `start` moved on; to be gone, its alpha is 0. A record
that breaks these ends the animation.

When you close stdout, or after 3 seconds, the session ends your binary with
whatever it started and turns the window off, and the live app shows. If you
crash, or anything else goes wrong, that's the same: no animation, never a stuck
screen. If the session itself dies or hangs, the kernel turns it off. Anything
that ends the app beneath cuts the transition short, and an app at another depth
than 16 bits gets none. `apps/transitions` is one with ten effects; on a host,
`cat from.raw to.raw | NEOCHUMBY_EFFECT=melt neochumby-transitions > stream`
shows what one writes.

### Services

What has to keep working while another app is in front (alarms, a night
schedule, music) belongs in the app's `service`. The session runs each
app's service, where what it needs of a neochumbyd is here, for as long as
neochumby runs:
- with the same environment as an app (`NEOCHUMBY_ROOT`, `HOME=/tmp`,
  `NEOCHUMBY_SESSION`), in a process group of its own, in the app's jail
  but without the screen or the touchscreen;
- **restarted when it exits**, after 1 second, then 2, 4 and so on up to a
  minute. A run of a minute or more starts the wait again from 1 second;
- **told what's in front:** `front <app>` on its pipe as it starts, and
  whenever another app comes to the front. Reading these is optional. A
  line is never cut; while the pipe is full, only the latest notice waits;
- **stopped as the session ends:** SIGTERM to its process group, then SIGKILL 5
  seconds later.

A service may write `open <app>` to its pipe, like an
app, but it doesn't exit after. That ends the app in front, so the session
takes it only:
- over the start app, from **any service** (an alarm, say); over any other
  app, only from the **start app's service**, so services don't fight over
  the screen;
- when the app in front doesn't say `interrupt = false`;
- not after the escape hatch, until an app is opened by hand (an `open`
  from the app in front), so a service can't trap the Chumby in an app gone
  wrong;
- not once the app in front has asked for something itself: what it asked
  for wins.

Which services run is decided as the session starts: one that needs a
neochumbyd starts on a paired Chumby only.

Anything else is ignored and logged, and so is an `open` for the app
already in front.

**The speaker.** When a service exits, the session mutes the speaker and
puts back the master volume the Chumby booted with,
through `neochumby::audio`, so a service that dies while playing can't
leave it on. If another live process holds the speaker (the handover's
claim, which `audio::Unmuted` and `audio::Speaker` make), it's left alone.
As the session ends, it does the same, waiting up to 3 seconds for the
volume.

In Rust, a service reads its notices with `Pipe::receive`, which doesn't
wait, and `Notice::parse`.

**Companions.** An app with a server half ships it as a second binary,
named by `companion`. neochumbyd runs it for each paired Chumby that opens
the app:
- **Opening:** the Chumby side calls
  `neochumby::companion::open(neochumby::companion!())`, which returns a
  `Link` to its companion. `companion!()` reads the app's `Cargo.toml` as
  it compiles: an app without a `companion`, or without `neochumbyd`, does
  not compile.
- **Through the session:** apps never hold the Chumby's key. The session
  opens the connection to neochumbyd for your app, and relays its frames
  over a socket it hands the app (`NEOCHUMBY_COMPANION`). It opens the
  companion of the app it started, named by the app's directory, so an app
  reaches only its own. Run by hand, as root, an app connects itself.
- **Messages:** define a type for each direction in the app's library
  crate, and a `neochumby_proto::channel::Channel` that pairs them (serde
  derives; postcard on the wire). The Chumby side sends and receives them
  with `open(...)?.typed::<YourChannel>()`, the companion with
  `neochumby_proto::channel::stdio::<YourChannel>()`; each end can send
  only its own direction's type, so halves that disagree don't compile.
  `apps/logs` does this.
- **Frames:** for raw bytes instead, `Link::send` and `Link::recv` (`None`
  once the companion has gone). On the companion's side they arrive on
  stdin and leave on stdout, a u32 big-endian length then the bytes
  (`neochumby_proto::frame`); a typed message is one such frame.
- **Environment:** the companion gets `NEOCHUMBY_CHUMBY` (the Chumby's name)
  and `NEOCHUMBY_STATE` (a directory of its own, also its HOME, with its
  TMPDIR in it). It should exit when its stdin closes.
- **The sandbox:** it may write only its own directory, and read the tree
  and the system ([SECURITY](SECURITY.md) has the details). Its stderr goes
  to neochumbyd's log. It gets only a short list of neochumbyd's
  environment: what it needs from the host comes in a `NEOCHUMBY_`
  variable, such as AirPlay's `NEOCHUMBY_AIRPLAY_PORT`.
- **Its own uid:** with `--app-uids`, a companion runs as a uid of its
  app's own (the same as its app's server program), with no other
  groups. Keep everything it writes in `NEOCHUMBY_STATE`: it can't write
  neochumbyd's state, the tree or another app's directory.
- **As WebAssembly:** a companion built for `wasm32-wasip1` and named in
  the manifest as a `.wasm` file runs under Wasmtime (neochumbyd's
  `wasm.rs`), in a process that is sandboxed, and under its app's uid, as
  above. Its state directory is its `.`, and nothing else of the disk is
  there; its environment is `NEOCHUMBY_CHUMBY` alone; it has no sockets.
  It reaches the network through one import, `neochumby` `https_get`:
  HTTPS GETs, without redirects, to only the hosts in the manifest's
  `network=host1,host2`, and only where they resolve to public addresses
  (not the server, its LAN, link-local, CGNAT or multicast; checked as the
  name is looked up and again once connected). It has 64 MiB, and traps
  if it runs five seconds without calling the host (waiting on stdin is a
  host call). neochumbyd runs wasm companions only when built with the
  `wasm-companions` cargo feature, as release builds are; without it,
  such a companion isn't started, and neochumbyd's log says why.

`apps/airplay` is a worked example of both halves, and `apps/logs` one
whose companion is optional.

**Server programs.** A server half that runs once on the server for all
its Chumbys, not once per Chumby (a household web page), is named by
`server`:
- **Starting:** neochumbyd starts it when it starts, sandboxed as a
  companion is. If it exits, it is started again after 1 s, then 2, 4 and
  so on up to a minute.
- **Stopping:** when neochumbyd stops, it gets SIGTERM, and SIGKILL five
  seconds later.
- **Environment:** `NEOCHUMBY_STATE` (the app's own directory, shared with
  its companions; its working directory and HOME, with its TMPDIR in it)
  and `NEOCHUMBY_TREE` (the app tree, to read the apps' manifests). Its
  stdout and stderr go to neochumbyd's log.
- **Ports:** it may bind only the TCP ports `listen` names, on kernels
  whose Landlock can say (Linux 6.7 on).
**Frontends.** An app's exec, in front, can talk to its own service:
the service listens with `neochumby::service::listen("<app>")`, and the
exec connects with `neochumby::service::connect("<app>")`; each gets a
`UnixStream`, and what goes over it is the app's. The socket is the
session's: it binds each service's as it starts, before any app runs,
and hands it to the service (`NEOCHUMBY_LISTENER`), so no app can take
another's name first. Another app can do the
same as that app's **frontend**: it shows the app in its place. Its
manifest says which (`frontend = "airplay"`), with an `exec` or a
`wasm`, in text mode or with `fb`. The owner approves it in the Chumby's settings,
`neochumbyd set NAME frontend_<app>=<frontend>` (`-` in the app's name
written `_`; or the same line in the stick's `neochumby.conf`), from the
session's next start. Then:
- the frontend is **opened in the app's place**, however the app is
  opened: from an app list, by a MUSIC button for a player, or by the
  app's own service;
- **its uid is let in** by the app's service (`NEOCHUMBY_CLIENTS`), and it
  is told which app it's for (`NEOCHUMBY_FRONTEND`). `connect` takes only
  a socket the session made. Unapproved, the service turns it away.
  Where jails are off (the emulator), every app is one user and nothing
  tells them apart;
- the app keeps everything else: its service, its companion, its
  `access`, and the player's `pause` and `resume`.

A frontend built as WebAssembly needs the same approval, and gets the same
connection from the wasm runner, under its own uid: `neochumby_guest::service`,
a stream that doesn't wait, and a `wait` for it and stdin together. The
runner connects **once, before it locks itself down**, to the app its
manifest names and only if the session says it's approved
(`NEOCHUMBY_FRONTEND`); after that it can open no socket. So it can't
connect again: once the service has closed, it asks the session to open the
app anew (`neochumby_guest::open("airplay")`) and exits. Unapproved, it runs,
and finds its service closed. In text mode the runner makes its terminal
raw, which the module can't. An app from the catalog can't be a frontend:
its installer leaves `frontend` out of the manifest it writes.

An app has at most one approved frontend. One that isn't in the tree, or
whose manifest names another app, is refused and logged, and the app
opens as itself.

### Writing an AirPlay frontend

AirPlay is three programs: the receiver, its companion on neochumbyd
(shairport-sync, with metadata and remote control); its service on the
Chumby, which keeps the only connection to the receiver, plays the audio
and is the player; and a frontend, in front. Its own is the now-playing
screen in text mode (`apps/airplay/src/frontend.rs`). Yours, in a
repository of its own, can take its place:

- **Depend on `neochumby-airplay-proto`** (`apps/airplay/proto`), as
  well as `neochumby`, from this repository's URL: it stays
  `publish = false`, off crates.io, until the first frontend outside
  this repository needs it there. Its
  `frontend` module has the messages, and its `VERSION` their protocol's
  version: messages are only ever added, and one a frontend doesn't know
  comes as `Received::Unknown`, to be passed over.
- **Connect** with `neochumby::service::connect(neochumby_airplay_proto::APP)`.
  The service says `Hello`, then everything it knows: whether it has its
  receiver, the receiver's name, the track, the cover (RGB565, at most
  128x128) and the state (playing or paused, the time gone and the
  length, the volume), and each change after. `NowPlaying` keeps them, and
  runs the time on while playing. Send `ToService::Control` for play/pause,
  next, previous and the volume. When the connection closes (the service
  restarts with its receiver), connect again.
- **As WebAssembly,** depend on `neochumby-guest` in place of `neochumby`,
  and take the connection the runner made: `neochumby_guest::service::connection()`.
  The messages, `Reader` and `send` are the same. `apps/airplay/wasm` is
  AirPlay's own screen so (`tools/tree OUT airplay ./apps/airplay/wasm`).
- **The manifest:** `frontend = "airplay"` and an `exec` (or a `wasm`); `fb` and
  `touch` in `access` to draw the screen yourself, or neither for text
  mode. Not `player`, `service` or `companion`: those stay AirPlay's, and
  AirPlay's service still opens AirPlay, and so your frontend, when a
  stream begins.
- **The owner approves it:** `neochumbyd set NAME frontend_airplay=<yours>`.

```rust
use std::time::Instant;

use neochumby_airplay_proto::frontend::{NowPlaying, ToFrontend, ToService};
use neochumby_airplay_proto::{APP, Control, Reader, Received, send};

fn main() -> std::io::Result<()> {
    let mut sock = neochumby::service::connect(APP)?;
    // What's playing, as it changes.
    let (mut reader, mut np) = (Reader::default(), NowPlaying::default());
    while let Some(m) = reader.next::<ToFrontend>(&mut sock)? {
        // A newer service's: nothing this frontend knows.
        let Received::Message(m) = m else { continue };
        np.apply(m, Instant::now());
        println!("{} - {} ({:?})", np.track.artist, np.track.title, np.state.play);
    }
    Ok(())
}

/// A tap on play/pause.
fn play_pause(sock: &mut std::os::unix::net::UnixStream) -> std::io::Result<()> {
    send(sock, &ToService::Control(Control::PlayPause))
}
```

To wait on touches and the service together, as AirPlay's own does,
`neochumby_sys::fd::readable` takes both. `dev/emulate-airplay` tests a
frontend on the emulator, where the receiver is a stand-in
(`dev/airplay-standin`), given the frontend's directory in a tree as its last
argument if it draws AirPlay's own screen, as `apps/airplay/wasm` does.

## Files in the tree

A Chumby keeps a copy of the tree on its FAT stick. Names must be ones it can take: A-Z a-z 0-9 `.` `_` `+` `-`, not starting
or ending with `.`, unique ignoring case, and not a DOS device name (`con`,
`aux.txt`). `neochumbyd manifest` lists anything left out. Only files that
change are sent, so keep names stable and leave identical files alone.

## Releases

A dated release is a signed tag on main, and a release made from it (`N`
counts the month's releases from 0: `v2026.10.0`):

    git tag -s vYYYY.MM.N -m vYYYY.MM.N origin/main
    git push origin vYYYY.MM.N
    gh release create vYYYY.MM.N --verify-tag --generate-notes

CI refuses a tag that isn't signed by a key GitHub knows. Its
`release` job then copies that commit's prebuilt, attested images and their
sources onto it from `dist-prebuilt`, and links qemu-chumby's build (a
manual CI run on main with `release` set does the same, creating the
release). It builds nothing, so cut one once main's CI has finished.
Every file on a release is attested, by the run on main that built it or by
the release's own, and the job uploads nothing that `gh attestation verify`
doesn't pass.
The mainline kernel track's image isn't in a release: CI builds it only
weekly (dist/README.md, "Mainline, weekly"), and the newest is on
`dist-prebuilt`.

A release also packages neochumbyd (`tools/deb`), from the payloads that main's
run on its commit tested and attested, so every release's commit needs main's
run within the last 90 days. A new kernel is a new dated release, like any other
change to the tree.

### The apt source

Once it is set up, a release also starts `.github/workflows/apt.yml`, which
remakes the apt source on GitHub Pages from the newest three releases'
packages (`tools/apt-repo`), signed. Until then the release says it skipped it,
and is otherwise the same. Setting it up, once:

1. **Settings, Actions, General:** add `actions/upload-pages-artifact@*` and
   `actions/deploy-pages@*` to the allowed actions.
2. **Settings, Pages:** set the source to GitHub Actions. This makes the
   `github-pages` environment, which should admit `main` only.
3. Make a signing key, in a directory of its own, and keep an offline copy: a
   new key means every user installing it by hand.

       export GNUPGHOME=$(mktemp -d)
       gpg --batch --passphrase '' --quick-gen-key 'neochumby apt source' ed25519 sign never
       gpg --armor --export-secret-keys > neochumby-apt.key

4. Store it as that environment's secret, not the repository's:
   `gh secret set APT_SIGNING_KEY --env github-pages < neochumby-apt.key`
5. Switch it on: `gh variable set APT_SOURCE --body on`
6. If a release with packages is already out:
   `gh workflow run apt.yml --ref main`

The public key is published with the source, as `apt/key.gpg`.

## Publishing the SDK crates

Six crates are published on crates.io, as an SDK for apps outside this
repository: experimental, and any release may break them. In dependency
order:

1. `neochumby-sys`, `neochumby-proto`, `neochumby-macros`,
   `neochumby-softfloat`
2. `neochumby-sync`
3. `neochumby`

The rest stay `publish = false`. `neochumby-ncurses` 0.0.2 is on
crates.io, but it isn't published any more.

- **A crate is released by hand, with a tag.** Raise its `version` in its
  Cargo.toml, and in `[workspace.dependencies]`, where the others take it
  by path and version, in a pull request. Once that's merged, tag the
  commit on main and push the tag:

      git tag -s neochumby-sync-v0.0.2 -m neochumby-sync-v0.0.2 origin/main
      git push origin neochumby-sync-v0.0.2

  CI's "Publish to crates.io" job then publishes that one crate. It
  checks that the tag names a published crate, at the version its
  Cargo.toml says, on a commit on main; nothing else runs for the tag. It
  attests the `.crate` it uploads: `gh attestation verify` checks one
  downloaded from crates.io. A
  crate whose dependency changed needs that dependency released first.
  At 0.0.x every release is incompatible with the one before, so raise
  the requirement in its dependents too, and release them after it.
  These versions are not the bundle's dated releases (vYYYY.MM.N).
- **Re-runs.** Re-running the job for a version already on crates.io
  passes and publishes nothing.
- **What's packaged.** Each crate's `include` lists what it carries: what
  it builds from, its README and its licence texts. CI's "Package the SDK
  crates" job packages them all on every run and builds each from its
  package, on the host and for the Chumby (`cargo publish --dry-run`), so
  `cargo package --list -p <crate>` and that job are where to look after
  changing one.
- **Later:** at 0.1 and above, `cargo semver-checks` against the published
  release will choose between a patch and a minor release.

## Pull requests

Keep a pull request to one change, explain why in its description, and make
sure CI is green. If you're changing how a Chumby boots
(`boot/userhook2`), test on a real one or say that you couldn't: a hook
that hangs stops the Chumby's boot. The hook runs under BusyBox 1.6 `sh`,
which has `sed` but no `sha256sum`, `printf`, `od` or `head -c`. Anything
it can't do goes in the session binary as a subcommand, like `neochumby
check-set`. It reaches a Chumby only by the stick being made again
(`tools/stick`). The dist emulator profile doesn't run its stock half.

### Test on a Chumby, or an emulated one, and show it

CI builds and unit-tests everything, but it can't tell whether a change
works on a Chumby. So a pull request that changes what runs on the Chumby
(`crates/neochumby`, `crates/neochumby-sys`, `apps/`, `boot/`) is
approved only once its description, or a comment, shows it running. There
are three ways, from quickest to most faithful:

1. **The emulator on the dist profile** (qemu-chumby's machine booting
   neochumby's Linux 7, with your tree on a USB stick): `dev/e2e TREE
   NEOCHUMBYD OUT` runs the scenarios, as CI does, or drive it by hand
   with `dev/emulate start`, `tap`, `button`, `shot` and `log` (see
   [Testing without a Chumby](#testing-without-a-chumby-devemulate)). It
   runs on Linux and macOS without root, and needs no firmware.
2. **The emulator on the stock profile**: the Chumby's stock firmware, from **your own device's** flash backup
   (qemu-chumby's README, "Images", says how to build the images; they
   never leave your machine), booting your tree from a USB stick as a
   Chumby does. Use it for anything that depends on the sideload from the stock
   boot: `NEOCHUMBY_EMU_PROFILE=stock E2E_SCENARIOS=stock dev/e2e TREE
   NEOCHUMBYD OUT` runs `dev/emulate-stock`. Put where
   your images are in `~/.config/neochumby/env.local`, which every
   checkout and worktree shares, or in `.env.local` at a checkout's root,
   which wins over it (git ignores it): `NEOCHUMBY_EMU_KERNEL=`, `_NAND=`,
   `_PSP=` lines, and for a real Chumby with `--device`, where its
   neochumbyd is (`NEOCHUMBY_EMU_HOST=`, `NEOCHUMBYD_DIR=`). `dev/emulate`
   and `dev/e2e` find them. CI can't, having no firmware (and it never
   will), so this suite is yours to run locally, and its results are the
   evidence.
3. **A real Chumby**, if you have one: deploy, then `neochumbyd log`,
   `neochumbyd shot` (see [On a Chumby](#on-a-chumby)). Needed for what no
   emulator models: timing, the touchscreen's noise, a USB stick's own
   behaviour, power cuts, the network.

**The evidence to include:**
- which of the three, and the commit you tested;
- the commands you ran, and what they reported: `dev/e2e`'s
  `OUT/summary.txt` (each scenario ok, skipped or FAILED), or a short log
  excerpt showing the behaviour;
- screenshots of **neochumby's** screens or your app's, as PNG, showing
  the change.

**Never attach:**
- the stock software's screens or artwork (the control panel, the Chumby
  logo or octopus, widgets), firmware, images, or anything from a
  device's settings ([docs/legal.md](docs/legal.md));
- anything that identifies you, your network or your device: addresses,
  host and network names, Wi-Fi names, a device's name or serial. Cut
  them from logs before pasting.

If you couldn't test something (no Chumby, or a path no emulator covers
yet), say which and why. A reviewer may run it on a Chumby for you.

### Scenarios run everywhere

The automated scenarios (`dev/emulate-boot`, `dev/emulate-smoke`,
`dev/emulate-pairing`, `dev/emulate-powercut`,
`dev/emulate-stock`, and any you add to `dev/e2e`) use only
`dev/emulate`'s verbs, `start`, `log`/`wait log`, `shot`, `tap`, `button`
and `stop`, so the same scenario runs on each of the emulator's profiles
(`--profile dist|stock`) and on a real Chumby (`--device NAME`,
through `neochumbyd`; remote input needs that Chumby set `dev=on`). Write
them so they pass on all of them:

1. **Assert on log lines** the session and apps print on purpose
   (`opening home`, `escape: ending …`), not on timing or on the order of
   unrelated lines. If a scenario needs to see something happen, print a
   line for it.
2. **Compare screenshots by regions of our own screens**, masking what
   changes (the clock, time-dependent pictures). Never compare against, or
   commit, the stock software's screens.
3. **Wait with timeouts the backend scales** (`dev/emulate scale`): the
   emulator boots a whole Chumby first, and a real Chumby is slow.
4. **What a backend can't do is skipped there, not failed**, with the
   reason: remote input can't reach an app that holds the top button
   itself (`button = true`), and the emulator has no network for a
   neochumbyd.
5. **Physical steps** (pull the power, plug in a stick) are prompts the
   runner shows and waits on, checked from the log afterwards; they run
   only with `--device` and someone there.
