//! xfdefrag-json as a process.
#![cfg(unix)]

use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Stdio};

/// An argument that is not UTF-8 (a path with Latin-1 bytes, say) is
/// refused like any argument that names nothing, never a panic (exit 101,
/// no `done`).
#[test]
fn a_non_utf8_argument_ends_with_done() {
    let out = Command::new(env!("CARGO_BIN_EXE_xfdefrag-json"))
        .args([
            "check".as_ref(),
            std::ffi::OsStr::from_bytes(b"/no/such/\xff.img"),
        ])
        .stdin(Stdio::piped())
        .output()
        .expect("run");
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(
        text.ends_with("{\"v\":1,\"event\":\"done\",\"exit\":2}\n"),
        "{text}"
    );
}
