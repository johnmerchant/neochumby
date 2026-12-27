//! A frontend's service, through the host API: a module that talks to a
//! real socket's other end, and one whose owner hasn't approved it.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

use neochumby_wamr::Runtime;
use neochumby_wasm::host::{Connection, Host};
use neochumby_wasm::manifest::Manifest;
use neochumby_wasm::{MAX_PAGES, STACK, exit_code, load, register};

/// Finds nothing to read, says "hi", waits for an answer and sends it back,
/// then reads until the service closes. Its exit code is where it got to:
/// 0 for all of it, 9 if the service was closed from the start.
const FRONTEND: &str = r#"(module
  (import "neochumby" "service_read" (func $read (param i32 i32) (result i32)))
  (import "neochumby" "service_write" (func $write (param i32 i32) (result i32)))
  (import "neochumby" "service_wait" (func $wait (param i32) (result i32)))
  (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "hi")
  (func $check (param $ok i32) (param $code i32)
    (if (i32.eqz (local.get $ok)) (then (call $exit (local.get $code)))))
  (func (export "_start") (local $n i32)
    (local.set $n (call $read (i32.const 64) (i32.const 32)))
    (call $check (local.get $n) (i32.const 9))
    (call $check (i32.eq (local.get $n) (i32.const -1)) (i32.const 1))
    (call $check (i32.eq (call $write (i32.const 0) (i32.const 2)) (i32.const 2)) (i32.const 2))
    (loop $answer
      (br_if $answer (i32.eqz (i32.and (call $wait (i32.const 5000)) (i32.const 2)))))
    (local.set $n (call $read (i32.const 64) (i32.const 32)))
    (call $check (i32.eq (local.get $n) (i32.const 4)) (i32.const 3))
    (call $check (i32.eq (call $write (i32.const 64) (local.get $n)) (i32.const 4)) (i32.const 4))
    (loop $open
      (drop (call $wait (i32.const 5000)))
      (br_if $open (call $read (i32.const 64) (i32.const 32))))
    ;; Closed: it stays so, and isn't waited for.
    (call $check (i32.eqz (call $write (i32.const 0) (i32.const 2))) (i32.const 5))
    (call $check (i32.eqz (i32.and (call $wait (i32.const 0)) (i32.const 2))) (i32.const 6))))"#;

/// Runs `wat` as a frontend, on `service`: its exit code.
fn run(rt: &Runtime, wat: &str, service: Option<UnixStream>) -> u8 {
    let manifest = Manifest::parse("wasm=x.wasm\nfrontend=airplay\n", Path::new("/"));
    let loaded = load(rt, wat::parse_str(wat).unwrap(), None, &manifest).unwrap();
    let mut host = Host::new("test", Box::new(std::io::sink()), Box::new(std::io::sink()), Box::new(std::io::empty()));
    if let Some(s) = service {
        s.set_nonblocking(true).unwrap();
        host.service = Some(Box::new(Connection::new(s.into())));
    }
    let mut inst = loaded.module.instantiate(STACK, MAX_PAGES, Box::new(host)).unwrap();
    exit_code(inst.call("_start"), "test")
}

/// One test, as WAMR's runtime starts once in a process.
#[test]
fn a_frontend_talks_to_its_service() {
    let rt = Runtime::init().unwrap();
    register(&rt).unwrap();
    let (ours, theirs) = UnixStream::pair().unwrap();
    let service = std::thread::spawn(move || {
        let mut s = theirs;
        let mut b = [0u8; 4];
        s.read_exact(&mut b[..2]).unwrap();
        assert_eq!(&b[..2], b"hi");
        s.write_all(b"ping").unwrap();
        s.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"ping");
    });
    assert_eq!(run(&rt, FRONTEND, Some(ours)), 0);
    service.join().unwrap();

    // Not approved: the runner gives it no connection, and it is closed.
    assert_eq!(run(&rt, FRONTEND, None), 9);

    // A buffer outside its memory traps.
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs.write_all(b"x").unwrap();
    let oob = r#"(module
      (import "neochumby" "service_read" (func $read (param i32 i32) (result i32)))
      (memory (export "memory") 1)
      (func (export "_start") (drop (call $read (i32.const 65530) (i32.const 100)))))"#;
    assert_eq!(run(&rt, oob, Some(ours)), 1);
}
