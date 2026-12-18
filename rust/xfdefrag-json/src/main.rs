//! xfdefrag-json: the engine behind the v1.3 CLI's `--json` contract, for
//! tests only (ADR-007): `xfdefrag-json ARGS` runs `xfdefrag ARGS --json`.
//!
//! - each event is one compact JSON line on stdout, byte for byte as
//!   json.c wrote it (escapes as `\u00XX`, numbers with 3 decimals);
//! - texts for people go to stderr;
//! - stdin is watched as json.c did: the line "stop", or its end, stops the
//!   run; so it must be an open pipe while the run lasts;
//! - if stdout cannot be written, the run stops (as stdout_retry) and
//!   nothing more is written;
//! - the exit code is the run's.
//!
//! Rust's runtime already ignores SIGPIPE and opens /dev/null on a closed
//! fd 0-2, as main() did in C.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::Serialize as _;
use serde_json::ser::{CharEscape, Formatter, Serializer};
use serde_json::Value;
use xfdefrag_engine::util::strerror;
use xfdefrag_engine::{run, RunOpts};

/// json.c's way of writing values: compact, every escaped control character
/// as `\u00xx` (lowercase, as snprintf "%04x"), DEL escaped too, floats "%.3f".
struct CFormatter;

impl Formatter for CFormatter {
    fn write_f64<W: ?Sized + Write>(&mut self, w: &mut W, v: f64) -> io::Result<()> {
        write!(w, "{v:.3}")
    }

    fn write_char_escape<W: ?Sized + Write>(&mut self, w: &mut W, e: CharEscape) -> io::Result<()> {
        let c: u8 = match e {
            CharEscape::Quote => return w.write_all(b"\\\""),
            CharEscape::ReverseSolidus => return w.write_all(b"\\\\"),
            CharEscape::Solidus => return w.write_all(b"/"),
            CharEscape::Backspace => 0x08,
            CharEscape::FormFeed => 0x0C,
            CharEscape::LineFeed => 0x0A,
            CharEscape::CarriageReturn => 0x0D,
            CharEscape::Tab => 0x09,
            CharEscape::AsciiControl(b) => b,
        };
        write!(w, "\\u{c:04x}")
    }

    fn write_string_fragment<W: ?Sized + Write>(
        &mut self,
        w: &mut W,
        frag: &str,
    ) -> io::Result<()> {
        // serde_json does not escape DEL; json.c does
        let mut parts = frag.split('\x7f');
        if let Some(p) = parts.next() {
            w.write_all(p.as_bytes())?;
        }
        for p in parts {
            w.write_all(b"\\u007f")?;
            w.write_all(p.as_bytes())?;
        }
        Ok(())
    }
}

/// One event as json.c's line, newline included.
fn line(v: &Value) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut ser = Serializer::with_formatter(&mut buf, CFormatter);
    // INFALLIBLE: a Value always serializes into a Vec
    let _ = v.serialize(&mut ser);
    buf.push(b'\n');
    buf
}

/// json.c's stdin_watch: "stop" (or "stop\r") on a line, or the end of
/// stdin (the GUI is gone), stops the run. Lines are cut at 255 bytes.
fn watch_stdin(stop: Arc<AtomicBool>) {
    let mut line: Vec<u8> = Vec::new();
    let mut stdin = io::stdin().lock();
    let mut c = [0u8; 1];
    loop {
        match stdin.read(&mut c) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
        if c[0] != b'\n' {
            if line.len() < 255 {
                line.push(c[0]);
            }
            continue;
        }
        let is_stop = line == b"stop" || line == b"stop\r";
        line.clear();
        if is_stop {
            break;
        }
    }
    stop.store(true, Ordering::SeqCst);
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a == "--json") {
        args.push("--json".into());
    }
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = Arc::clone(&stop);
        if std::thread::Builder::new()
            .name("stdin-watch".into())
            .spawn(move || watch_stdin(stop))
            .is_err()
        {
            // main.c: "cannot watch stdin for 'stop'"
            let _ = io::stderr().write_all(b"error: cannot watch stdin for 'stop'\n");
            println!(
                "{{\"v\":1,\"event\":\"error\",\"code\":\"error\",\"message\":\"cannot watch stdin for 'stop'\"}}"
            );
            println!("{{\"v\":1,\"event\":\"done\",\"exit\":1}}");
            std::process::exit(1);
        }
    }
    let opts = RunOpts {
        stop: Arc::clone(&stop),
        log: Some(Box::new(|t: &str| {
            let _ = io::stderr().write_all(t.as_bytes());
        })),
    };
    // json.c's json_end + stdout_retry: after a failed write, nothing more
    let mut dead = false;
    let rc = run(&args, opts, &mut |v| {
        if dead {
            return;
        }
        let mut out = io::stdout().lock();
        if let Err(e) = out.write_all(&line(&v)).and_then(|()| out.flush()) {
            dead = true;
            // EPIPE: whoever would read this is gone
            if e.kind() != io::ErrorKind::BrokenPipe {
                let why = match e.raw_os_error() {
                    Some(n) => strerror(n),
                    None => "nothing written".to_string(),
                };
                let _ = writeln!(
                    io::stderr(),
                    "error: cannot write to stdout ({why}); stopping"
                );
            }
            stop.store(true, Ordering::SeqCst);
        }
    });
    std::process::exit(rc);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lines_are_byte_for_byte_json_c() {
        let v = json!({"v":1,"event":"error","code":"io","message":"a\"b\\c\nd\te\u{1}f\u{7f}g/é"});
        assert_eq!(
            String::from_utf8(line(&v)).unwrap_or_default(),
            "{\"v\":1,\"event\":\"error\",\"code\":\"io\",\
             \"message\":\"a\\\"b\\\\c\\u000ad\\u0009e\\u0001f\\u007fg/é\"}\n"
        );
        let r = json!({"v":1,"event":"result","elapsed":2.0,"steps":3,"stopped":false});
        assert_eq!(
            String::from_utf8(line(&r)).unwrap_or_default(),
            "{\"v\":1,\"event\":\"result\",\"elapsed\":2.000,\"steps\":3,\"stopped\":false}\n"
        );
    }
}
