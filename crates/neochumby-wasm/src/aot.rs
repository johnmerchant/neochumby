//! Which module the runner loads: the AOT-compiled one when the tree has it
//! and it is the one compiled from this `.wasm` for this runner, else the
//! bytecode, run by the fast interpreter.
//!
//! An `.aot` is native code: it is only ever compiled by neochumbyd or by
//! tools/tree on the PC, from the pinned `.wasm`, with bounds checks on, and
//! never taken from an app's author. The tree records what each was
//! compiled from and for beside it, in the manifest:
//!
//!   aot=neochumby-clock.aot
//!   aot-key=sha256:<the .wasm's>/wamr:<version>/<flags>      (key)
//!   aot-sha256=<the .aot's own>
//!
//! The runner checks all three, and that the `.wasm` really is bytecode (an
//! AOT module named `.wasm` would otherwise be loaded as one: WAMR goes by
//! the magic number).

use neochumby_proto::Sha256;
use neochumby_proto::manifest::Aot;

/// How every `.aot` is compiled, as one word for the key: wamrc
/// `--target=armv5te --target-abi=eabi --cpu=arm926ej-s`, bounds checks on,
/// by a wamrc built without WAMR's own native libraries (tools/wamrc).
///
/// That last matters. A wamrc that knows a native's signature (WAMR's own
/// WASI, say) compiles a call to it as a direct call in WAMR's native
/// calling convention, with pointers already converted; the runner's host
/// functions are raw natives, called with a slot array, and would take
/// the module's arguments as an address. Built without them, wamrc calls
/// every import through WAMR's own invoke, as the interpreter does.
pub const FLAGS: &str = "armv5te-eabi-arm926ej-s-bounds-nonatives";

/// The arguments to wamrc that [`FLAGS`] names (tools/tree and neochumbyd
/// pass these, and nothing else).
pub const WAMRC_ARGS: &[&str] = &["--target=armv5te", "--target-abi=eabi", "--cpu=arm926ej-s", "--bounds-checks=1"];

/// WebAssembly bytecode's magic number and version 1.
const WASM_MAGIC: &[u8] = b"\0asm\x01\0\0\0";

/// What an `.aot` compiled from `wasm` for this runner is recorded as.
pub fn key(wasm: &[u8]) -> String {
    format!("sha256:{}/wamr:{}/{FLAGS}", Sha256::of(wasm), neochumby_wamr::VERSION)
}

/// Whether `bytes` are WebAssembly bytecode, not an AOT module or anything
/// else.
pub fn is_bytecode(bytes: &[u8]) -> bool {
    bytes.starts_with(WASM_MAGIC)
}

/// The module to load: the `.aot`'s bytes if `aot` (its bytes, with what the
/// manifest recorded for it) is this `.wasm`'s, compiled for this runner;
/// else None and why not, for the log.
pub fn choose(wasm: &[u8], aot: Option<(Vec<u8>, &Aot)>) -> Result<Vec<u8>, String> {
    let Some((bytes, recorded)) = aot else {
        return Err("no .aot: the interpreter runs it, slowly".into());
    };
    let want = key(wasm);
    if recorded.key != want {
        return Err(format!(
            "its .aot was compiled from another .wasm or for another runner (recorded {}, this is {want}): the interpreter runs it",
            recorded.key
        ));
    }
    if recorded.sha256 != Sha256::of(&bytes) {
        return Err("its .aot isn't the one its compiler recorded: refused; the interpreter runs it".into());
    }
    if is_bytecode(&bytes) {
        return Err("its .aot is bytecode, not compiled: the interpreter runs it".into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WASM: &[u8] = b"\0asm\x01\0\0\0";
    const AOT: &[u8] = b"\0aot\x03\0\0\0native";

    fn record(key: &str) -> Aot {
        Aot { file: "app.aot".parse().unwrap(), key: key.into(), sha256: Sha256::of(AOT) }
    }

    #[test]
    fn takes_only_the_aot_compiled_from_this_wasm_for_this_runner() {
        let k = key(WASM);
        assert!(k.starts_with("sha256:") && k.contains(neochumby_wamr::VERSION) && k.ends_with(FLAGS));
        assert_eq!(choose(WASM, Some((AOT.to_vec(), &record(&k)))).unwrap(), AOT);
        assert!(choose(WASM, None).is_err());
    }

    #[test]
    fn a_forged_or_stale_aot_is_refused() {
        let k = key(WASM);
        // Another .wasm's, or another runner's.
        let other = key(b"\0asm\x01\0\0\0\x00");
        assert!(choose(WASM, Some((AOT.to_vec(), &record(&other)))).is_err());
        let older = k.replace(neochumby_wamr::VERSION, "1.0.0");
        assert!(choose(WASM, Some((AOT.to_vec(), &record(&older)))).is_err());
        // Swapped for other native code, with the key left as it was.
        let forged = b"\0aot\x03\0\0\0evil".to_vec();
        let e = choose(WASM, Some((forged, &record(&k)))).unwrap_err();
        assert!(e.contains("refused"), "{e}");
    }

    #[test]
    fn bytecode_is_told_from_compiled_code() {
        assert!(is_bytecode(WASM));
        assert!(!is_bytecode(AOT));
        assert!(!is_bytecode(b"\x7fELF"));
    }
}
