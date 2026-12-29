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

use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::Serialize as _;
use serde_json::ser::{CharEscape, Formatter, Serializer};
use serde_json::Value;
#[cfg(unix)]
use xfdefrag_engine::out::json_text;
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

/// Wait until `fd` can be read (POLLIN) or written (POLLOUT): json.c's
/// answer to EAGAIN on a non-blocking stdin or stdout.
#[cfg(unix)]
fn wait_fd(fd: i32, events: i16) -> io::Result<()> {
    let mut p = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    // SAFETY: `p` is one pollfd, valid for the call.
    if unsafe { libc::poll(&mut p, 1, -1) } < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    Ok(())
}

/// Windows has no non-blocking stdin or stdout.
#[cfg(windows)]
fn wait_fd(_fd: i32, _events: i16) -> io::Result<()> {
    Ok(())
}
#[cfg(unix)]
use libc::{POLLIN, POLLOUT};
#[cfg(windows)]
const POLLIN: i16 = 0;
#[cfg(windows)]
const POLLOUT: i16 = 0;

/// `a` as the engine takes it: bytes that are not UTF-8 become U+FFFD, as
/// json.c prints them (std::env::args would panic on them).
fn arg(a: std::ffi::OsString) -> String {
    #[cfg(unix)]
    return json_text(std::os::unix::ffi::OsStrExt::as_bytes(&*a));
    #[cfg(windows)]
    a.to_string_lossy().into_owned()
}

/// json.c's stdin_watch: returns at the line "stop" (or "stop\r") on `r`
/// (read from `fd`), or at its end (whoever launched it is gone) or a read
/// error.
fn wait_for_stop(mut r: impl BufRead, fd: i32) {
    let mut l = Vec::new();
    loop {
        // read_until retries on EINTR and keeps what it read before an error
        match r.read_until(b'\n', &mut l) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let _ = wait_fd(fd, POLLIN); // as json.c, whatever poll says
            }
            Ok(_) if l.ends_with(b"\n") && l != b"stop\n" && l != b"stop\r\n" => l.clear(),
            _ => break,
        }
    }
}

/// json.c's json_end: the whole line on `w` (writing to `fd`), then a flush.
fn write_line(w: &mut impl Write, fd: i32, mut b: &[u8]) -> io::Result<()> {
    // stdout_retry: EINTR again, EAGAIN once it can be written
    let retry = |e: io::Error| match e.kind() {
        io::ErrorKind::Interrupted => Ok(()),
        io::ErrorKind::WouldBlock => wait_fd(fd, POLLOUT),
        _ => Err(e),
    };
    while !b.is_empty() {
        match w.write(b) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => b = &b[n..],
            Err(e) => retry(e)?,
        }
    }
    while let Err(e) = w.flush() {
        retry(e)?;
    }
    Ok(())
}

fn main() {
    let mut args: Vec<String> = std::env::args_os().skip(1).map(arg).collect();
    if !args.iter().any(|a| a == "--json") {
        args.push("--json".into());
    }
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = Arc::clone(&stop);
        if std::thread::Builder::new()
            .name("stdin-watch".into())
            .spawn(move || {
                wait_for_stop(io::stdin().lock(), 0);
                stop.store(true, Ordering::SeqCst);
            })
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
        stop_after_file: Arc::default(),
        stop_reading: false, // the v1.3.0 did not (ADR-028)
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
        if let Err(e) = write_line(&mut out, 1, &line(&v)) {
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
    #[cfg(unix)]
    use std::{
        io::{BufReader, Read},
        os::unix::{io::AsRawFd, net::UnixStream},
        time::{Duration, Instant},
    };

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

    /// json.c polls a non-blocking stdin that has nothing yet (EAGAIN): only
    /// "stop" or the end stops the run, never an empty pipe.
    #[cfg(unix)]
    #[test]
    fn an_empty_non_blocking_stdin_is_waited_for() {
        let (r, mut w) = UnixStream::pair().expect("pair");
        r.set_nonblocking(true).expect("O_NONBLOCK");
        let t0 = Instant::now();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let _ = w.write_all(b"go on\nsto");
            std::thread::sleep(Duration::from_millis(100));
            let _ = w.write_all(b"p\nnever read\n");
            w
        });
        wait_for_stop(BufReader::new(&r), r.as_raw_fd());
        assert!(
            t0.elapsed() >= Duration::from_millis(400),
            "{:?}",
            t0.elapsed()
        );
        let _ = writer.join();
    }

    /// json.c polls a non-blocking stdout that is full (EAGAIN): every event
    /// gets out whole, the run goes on.
    #[cfg(unix)]
    #[test]
    fn a_full_non_blocking_stdout_is_waited_for() {
        let (mut r, mut w) = UnixStream::pair().expect("pair");
        w.set_nonblocking(true).expect("O_NONBLOCK");
        let reader = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200)); // let it fill
            let mut got = Vec::new();
            let _ = r.read_to_end(&mut got);
            got
        });
        let ev = vec![b'x'; 1 << 20];
        let fd = w.as_raw_fd();
        assert!(write_line(&mut w, fd, &ev).is_ok());
        drop(w);
        assert_eq!(reader.join().map(|g| g.len()).unwrap_or(0), ev.len());
    }
}
