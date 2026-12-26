//! Messages and `--json` events: util.c (msg, vmsg, warnmsg, errmsg,
//! errcode, errcode_scope) and json.c, with the C globals in a per-run
//! context (ADR-006).
//!
//! `run()` (lib.rs) runs the engine on a thread of its own and installs a
//! [`Run`] there; every event and log line goes back to the caller's thread
//! and waits until the caller has handed it on, so that nothing is lost when
//! a crash hook ends the process (ADR-008). Without an installed run (unit
//! tests), a default one keeps the output in [`Run::captured`].

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

use serde_json::{Map, Value};

use crate::report::Live;
use crate::util::{utf8_decode, UTF8_INVALID};

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERR: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_STOPPED: i32 = 3;
pub const EXIT_RECOVER: i32 = 4;

/// "v" of every event (json.c JSON_VERSION).
pub const JSON_VERSION: u64 = 1;

/// What the engine hands to the caller of `run()`.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// One `--json` event.
    Event(Value),
    /// Text for people (stderr of the C CLI); not part of the contract.
    Log(String),
}

/// The channel to the caller's thread: each item is acknowledged once the
/// caller has handed it on.
pub(crate) struct Link {
    pub(crate) tx: mpsc::Sender<Out>,
    pub(crate) ack: mpsc::Receiver<()>,
}

/// The C globals of one run (ADR-006).
pub struct Run {
    /// `g_stop`: "Parar" in the app, "stop"/EOF on stdin for xfdefrag-json.
    pub stop: Arc<AtomicBool>,
    /// RunOpts::stop_after_file: stop once the file under way is done.
    pub stop_after_file: Arc<AtomicBool>,
    /// RunOpts::stop_reading: a stop also cuts the first reading.
    pub stop_reading: bool,
    /// `g_changed`: this run has written to the volume (never cleared).
    pub changed: bool,
    /// `g_verbose` (-v, repeatable).
    pub verbose: i32,
    /// `g_quiet` (-q).
    pub quiet: bool,
    /// `g_fd`: --fd N, or -1.
    pub fd: i32,
    code_next: Option<&'static str>,
    code_scope: Option<&'static str>,
    /// report.c's live map state (`L`), json part.
    pub live: Live,
    link: Option<Link>,
    /// Output when no caller is linked (unit tests).
    pub captured: Vec<Out>,
    /// "Parar" comes during the read after this many (None: never), and the
    /// bytes read from the drive once it has come.
    #[cfg(test)]
    pub(crate) stop_at_read: Option<u32>,
    /// That is stop_after_file, not stop.
    #[cfg(test)]
    pub(crate) stop_gently: bool,
    #[cfg(test)]
    pub(crate) read_late: u64,
}

impl Default for Run {
    /// A fresh context, as the C globals are at program start.
    fn default() -> Run {
        Run {
            stop: Arc::new(AtomicBool::new(false)),
            stop_after_file: Arc::new(AtomicBool::new(false)),
            stop_reading: false,
            changed: false,
            verbose: 0,
            quiet: false,
            fd: -1,
            code_next: None,
            code_scope: None,
            live: Live::default(),
            link: None,
            captured: Vec::new(),
            #[cfg(test)]
            stop_at_read: None,
            #[cfg(test)]
            stop_gently: false,
            #[cfg(test)]
            read_late: 0,
        }
    }
}

impl Run {
    pub(crate) fn with_link(
        stop: Arc<AtomicBool>,
        stop_after_file: Arc<AtomicBool>,
        stop_reading: bool,
        link: Link,
    ) -> Run {
        Run {
            stop,
            stop_after_file,
            stop_reading,
            link: Some(link),
            ..Run::default()
        }
    }
}

#[cfg(test)]
impl Run {
    /// The events captured so far (unit tests).
    pub(crate) fn events(&self) -> Vec<Value> {
        self.captured
            .iter()
            .filter_map(|o| match o {
                Out::Event(v) => Some(v.clone()),
                Out::Log(_) => None,
            })
            .collect()
    }
}

thread_local! {
    static RUN: RefCell<Option<Run>> = const { RefCell::new(None) };
}

/// Make `r` the context of this thread (`run()` does it on its thread).
pub fn install(r: Run) {
    RUN.with(|c| *c.borrow_mut() = Some(r));
}

/// Take this thread's context away (and with it the link to the caller).
pub fn uninstall() -> Option<Run> {
    RUN.with(|c| c.borrow_mut().take())
}

/// Use the context of this run. Do not call output functions from `f`.
pub fn with_run<R>(f: impl FnOnce(&mut Run) -> R) -> R {
    RUN.with(|c| {
        let mut b = c.borrow_mut();
        f(b.get_or_insert_with(Run::default))
    })
}

/// `g_stop`
pub fn stopped() -> bool {
    with_run(|r| r.stop.load(Ordering::SeqCst))
}

/// Whether no other file may be begun: asked to stop, now or after this one.
pub fn stopping() -> bool {
    stopped() || with_run(|r| r.stop_after_file.load(Ordering::SeqCst))
}

/// Set `g_stop`, as "Parar" does (tests).
#[cfg(test)]
pub(crate) fn set_stop() {
    with_run(|r| r.stop.store(true, Ordering::SeqCst));
}

/// RunOpts::stop_reading
pub fn stop_reading() -> bool {
    with_run(|r| r.stop_reading)
}

/// A read of `n` bytes from the drive (tests).
#[cfg(test)]
pub(crate) fn note_read(n: usize) {
    with_run(|r| {
        if r.stop.load(Ordering::SeqCst) {
            r.read_late += n as u64;
        }
        match &mut r.stop_at_read {
            Some(0) if r.stop_gently => r.stop_after_file.store(true, Ordering::SeqCst),
            Some(0) => r.stop.store(true, Ordering::SeqCst),
            Some(left) => *left -= 1,
            None => {}
        }
    });
}

/// `g_changed`
pub fn changed() -> bool {
    with_run(|r| r.changed)
}

/// `g_changed = 1`
pub fn set_changed() {
    with_run(|r| r.changed = true);
}

/// `g_verbose`
pub fn verbose() -> i32 {
    with_run(|r| r.verbose)
}

/// `g_fd`
pub fn fd() -> i32 {
    with_run(|r| r.fd)
}

/// Hand one item to the caller and wait until it has been handed on.
fn deliver(o: Out) {
    RUN.with(|c| {
        let mut b = c.borrow_mut();
        let r = b.get_or_insert_with(Run::default);
        match &r.link {
            Some(l) => {
                if l.tx.send(o).is_ok() {
                    // the caller acknowledges each item; Err: it is gone
                    let _ = l.ack.recv();
                }
            }
            None => r.captured.push(o),
        }
    });
}

/// Text for people: the C CLI's stderr with --json (RunOpts::log).
pub fn log(text: &str) {
    deliver(Out::Log(text.to_string()));
}

/// `errcode`: the code ("mounted", "io", ...) of the next errmsg/warnmsg,
/// forgotten once used.
pub fn errcode(code: &'static str) {
    with_run(|r| r.code_next = Some(code));
}

/// `errcode_scope`: the code of errors without their own until it is set
/// again; returns the previous one (None: "error").
pub fn errcode_scope(code: Option<&'static str>) -> Option<&'static str> {
    with_run(|r| std::mem::replace(&mut r.code_scope, code))
}

/// `msg` (use `msg!`): informative text, silenced by -q.
pub fn msg_str(text: &str) {
    if with_run(|r| r.quiet) {
        return;
    }
    log(text);
}

/// `vmsg` (use `vmsg!`): text shown with -v only, silenced by -q.
pub fn vmsg_str(text: &str) {
    if with_run(|r| r.verbose == 0 || r.quiet) {
        return;
    }
    log(text);
}

/// `warnmsg` (use `warnmsg!`): "warning: " text, and a `warning` event with
/// the pending errcode or "warning".
pub fn warnmsg_str(text: &str) {
    let code = with_run(|r| r.code_next.take().unwrap_or("warning"));
    log(&format!("warning: {text}"));
    json_message("warning", code, text);
}

/// `errmsg` (use `errmsg!`): "error: " text, and an `error` event with the
/// pending errcode, else the errcode_scope, else "error".
pub fn errmsg_str(text: &str) {
    let code = with_run(|r| r.code_next.take().or(r.code_scope).unwrap_or("error"));
    log(&format!("error: {text}"));
    json_message("error", code, text);
}

/// `msg(fmt, ...)`
#[macro_export]
macro_rules! msg {
    ($($a:tt)*) => { $crate::out::msg_str(&format!($($a)*)) };
}

/// `vmsg(fmt, ...)`
#[macro_export]
macro_rules! vmsg {
    ($($a:tt)*) => { $crate::out::vmsg_str(&format!($($a)*)) };
}

/// `warnmsg(fmt, ...)`
#[macro_export]
macro_rules! warnmsg {
    ($($a:tt)*) => { $crate::out::warnmsg_str(&format!($($a)*)) };
}

/// `errmsg(fmt, ...)`
#[macro_export]
macro_rules! errmsg {
    ($($a:tt)*) => { $crate::out::errmsg_str(&format!($($a)*)) };
}

// ------------------------------------------------------------------
// Events (json.c)
// ------------------------------------------------------------------

/// json.c `put_string`'s text: invalid UTF-8 becomes U+FFFD, one per
/// invalid byte (not per sequence, as `String::from_utf8_lossy` does).
pub fn json_text(s: &[u8]) -> String {
    let mut out = String::with_capacity(s.len());
    let mut p = 0;
    while p < s.len() {
        let mut q = p;
        let c = utf8_decode(s, &mut q);
        if c & UTF8_INVALID != 0 {
            out.push('\u{FFFD}');
            p += 1;
        } else {
            // INFALLIBLE: utf8_decode returned a valid scalar value
            out.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
            p = q;
        }
    }
    out
}

/// What `snprintf(buf, n, "%s", s)` keeps of `s`: its first `n - 1` bytes,
/// as json.c prints them (a cut character becomes U+FFFD).
pub(crate) fn cut(s: &[u8], n: usize) -> String {
    json_text(&s[..s.len().min(n.saturating_sub(1))])
}

/// One event, built in the C's order (`json_begin`, `json_str`, ...,
/// `json_end`): "v" and "event" first, then the fields as added.
#[derive(Debug, Clone)]
pub struct Event(Map<String, Value>);

impl Event {
    /// `json_begin(event)`
    pub fn new(event: &str) -> Event {
        let mut m = Map::new();
        m.insert("v".into(), Value::from(JSON_VERSION));
        m.insert("event".into(), Value::from(event));
        Event(m)
    }

    /// `json_str(key, val)`
    pub fn str(mut self, k: &str, v: &str) -> Event {
        self.0.insert(k.into(), Value::from(v));
        self
    }

    /// `json_u64(key, val)`
    pub fn u64(mut self, k: &str, v: u64) -> Event {
        self.0.insert(k.into(), Value::from(v));
        self
    }

    /// `json_num(key, val)`: printed "%.3f" by C, so rounded to 3 decimals.
    pub fn num(mut self, k: &str, v: f64) -> Event {
        let r: f64 = format!("{v:.3}").parse().unwrap_or(v);
        self.0.insert(k.into(), Value::from(r));
        self
    }

    /// `json_bool(key, val)`
    pub fn bool(mut self, k: &str, v: bool) -> Event {
        self.0.insert(k.into(), Value::from(v));
        self
    }

    /// A list of numbers (not in v1.3).
    pub fn nums(mut self, k: &str, v: Vec<u32>) -> Event {
        self.0.insert(k.into(), Value::from(v));
        self
    }

    /// The event as a JSON value.
    pub fn value(self) -> Value {
        Value::Object(self.0)
    }

    /// `json_end()`: hand it to the caller.
    pub fn emit(self) {
        emit(self.value());
    }
}

/// Hand one event to the caller of `run()`.
pub fn emit(v: Value) {
    deliver(Out::Event(v));
}

/// `json_message`: an `error`/`warning` event. The message is what C's
/// `vsnprintf` into 2048 bytes kept (at most 2047 bytes), without its
/// trailing newlines.
pub fn json_message(event: &str, code: &str, text: &str) {
    let mut m = text.as_bytes();
    if m.len() > 2047 {
        m = &m[..2047];
    }
    while let [rest @ .., b'\n'] = m {
        m = rest;
    }
    Event::new(event)
        .str("code", code)
        .str("message", &json_text(m))
        .emit();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn logs(r: &Run) -> Vec<String> {
        r.captured
            .iter()
            .filter_map(|o| match o {
                Out::Log(t) => Some(t.clone()),
                Out::Event(_) => None,
            })
            .collect()
    }

    #[test]
    fn errmsg_uses_next_code_then_scope_then_error() {
        install(Run::default());
        errcode("io");
        errmsg!("read error at offset {}: {}\n", 512, "Input/output error");
        // the code is forgotten once used
        errmsg!("plain\n");
        let prev = errcode_scope(Some("inconsistent"));
        assert_eq!(prev, None);
        errmsg!("in scope\n");
        errcode("dirty");
        errmsg!("own code wins over the scope\n");
        assert_eq!(errcode_scope(prev), Some("inconsistent"));
        errmsg!("scope gone\n");
        let r = uninstall().unwrap_or_default();
        let ev = r.events();
        let codes: Vec<&str> = ev
            .iter()
            .map(|e| e["code"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(codes, vec!["io", "error", "inconsistent", "dirty", "error"]);
        // the stderr text keeps its prefix and newline, the event drops the newline
        assert_eq!(
            logs(&r)[0],
            "error: read error at offset 512: Input/output error\n"
        );
        assert_eq!(
            r.events()[0],
            json!({"v":1,"event":"error","code":"io",
                   "message":"read error at offset 512: Input/output error"})
        );
    }

    #[test]
    fn warnmsg_ignores_the_scope() {
        install(Run::default());
        errcode_scope(Some("inconsistent"));
        warnmsg!("careful\n");
        errcode("dirty");
        warnmsg!("dirty\n\n");
        let r = uninstall().unwrap_or_default();
        let ev = r.events();
        assert_eq!(ev[0]["code"], "warning");
        assert_eq!(ev[0]["event"], "warning");
        assert_eq!(ev[1]["code"], "dirty");
        assert_eq!(ev[1]["message"], "dirty"); // every trailing newline goes
        assert_eq!(logs(&r)[1], "warning: dirty\n\n");
    }

    #[test]
    fn event_keys_keep_c_order() {
        let v = Event::new("result")
            .bool("dry_run", true)
            .u64("steps", 3)
            .num("elapsed", 1.23456)
            .str("z", "a")
            .value();
        let keys: Vec<&String> = v
            .as_object()
            .map(|m| m.keys().collect())
            .unwrap_or_default();
        assert_eq!(keys, ["v", "event", "dry_run", "steps", "elapsed", "z"]);
        assert_eq!(v["elapsed"], json!(1.235)); // "%.3f"
    }

    #[test]
    fn json_text_replaces_each_invalid_byte() {
        // from_utf8_lossy would give one U+FFFD for E2 82; json.c gives two
        assert_eq!(json_text(&[b'a', 0xE2, 0x82, b'b']), "a\u{FFFD}\u{FFFD}b");
        assert_eq!(json_text("é€".as_bytes()), "é€");
        assert_eq!(json_text(&[0xC1, 0x81]), "\u{FFFD}\u{FFFD}");
    }

    #[test]
    fn json_message_truncates_like_vsnprintf_2048() {
        install(Run::default());
        // 2046 ASCII bytes then "é": the cut at 2047 splits the é
        let text = format!("{}é\n", "x".repeat(2046));
        json_message("error", "io", &text);
        let r = uninstall().unwrap_or_default();
        let m = r.events()[0]["message"].as_str().unwrap_or("").to_string();
        assert_eq!(m.len(), 2046 + 3);
        assert!(m.ends_with('\u{FFFD}'));
    }

    #[test]
    fn quiet_and_verbose_gate_texts_not_events() {
        install(Run::default());
        msg!("shown\n");
        vmsg!("hidden without -v\n");
        with_run(|r| r.verbose = 1);
        vmsg!("shown with -v\n");
        with_run(|r| r.quiet = true);
        msg!("hidden by -q\n");
        errmsg!("errors still go out\n");
        let r = uninstall().unwrap_or_default();
        assert_eq!(
            logs(&r),
            vec!["shown\n", "shown with -v\n", "error: errors still go out\n"]
        );
        assert_eq!(r.events().len(), 1);
    }
}
