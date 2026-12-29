//! XFDefrag engine: defragments exFAT, FAT32 and NTFS volumes.
//!
//! The port of the v1.3.0 C CLI (`src/` at that tag) in its `--json` mode
//! (`rust/DECISIONS.md`, ADR-001..003). [`run`] takes the CLI's arguments
//! (without the program name) and hands each event to `sink`, as the CLI
//! wrote JSON Lines on stdout:
//!
//! - every event has `"v": 1` and `"event"`; the last one is `done` (none
//!   after a panic, see [`run`]) with `exit`, the exit code `run` returns:
//!   0 ok, 1 error, 2 usage, 3 stopped, 4 the volume needs `recover`;
//! - `error` and `warning` carry `code` and `message`;
//! - setting `RunOpts::stop` works like "stop" on the CLI's stdin: the
//!   step in progress finishes or is abandoned, nothing is left half-moved;
//! - text for people goes to `RunOpts::log` and is not part of the contract.
//!
//! The events, their fields and the codes are those of `docs/json.md` at
//! tag v1.3.0, which this crate's documentation replaces (ADR-002).
//!
//! Since v1.6 there is one command more, `format` (ADR-017,
//! [`format::cmd_format`]). It always sends first a `format_sizes` event
//! per file system (`fs`, `sector_size`, `volume_bytes`, `default`, and
//! `sizes`: `unit`, `ok`, `clusters` or `reason`), which is all `format -n
//! DEVICE` does. With `--type exfat|fat32 [--unit BYTES] [--label TEXT]`
//! it then sends `format` (`fs`, `cluster_size`, `clusters`, `total_bytes`,
//! `label`, `dry_run`) and, with `-y`, formats with `progress` events of
//! phase "format" (`bytes_copied`, `bytes_total`, `elapsed`, `stopping`).
//! Its own error codes: `cluster_size` and `bad_label`.
//!
//! Since v1.6.3 the caller can choose where a copy goes (ADR-018): `check
//! --gaps` adds a `gaps` event with every free run (`runs`: start, length,
//! start, length…, in clusters and disk order), and `copy --start CLUSTER`
//! puts the file from that cluster on, or fails with `gap_taken`, before
//! writing anything, when it does not fit there. Without `--start` the file
//! goes in the smallest free run that holds it, the first of them if several
//! are as small.
//!
//! Since v1.6.6 the `cells` of a `progress` event show the work in progress
//! (ADR-021): 4 and 5 are what was read and written since the previous event,
//! what is already in its final place is 1 though its file still has pieces
//! elsewhere, and the space reserved by a step is 0 until it is written. Since
//! v1.6.7 `copy` sends `cells` too, and phase "verify" while it reads back what
//! it wrote (ADR-022). Also since v1.6.7, some errors have codes of their own:
//! `journal_write` (the journal on this computer; until then `journal`, now
//! only the one on the drive), `read_only` (until then `io`) and the warning
//! `media_failure` (it had none). Since v1.6.8 `progress` also says how much of
//! `bytes_copied` was read back and matches what was written (`bytes_verified`,
//! all but `format`; ADR-025).
//!
//! Since v1.7.1, with `RunOpts::stop_reading`, a stop also cuts the first
//! reading of the volume, while nothing has been written (ADR-028): the run
//! ends with 3 and no `info`; `defrag` still sends its `result`. Also since
//! v1.7.1, the `volume` events of `list` have `media_removable`: whether the
//! system says that the media comes out of the drive (a card, a USB stick), as
//! it does not say of an external hard disk; `removable` is true for both.
//!
//! Since v1.7.2, with `RunOpts::stop_after_file`, `defrag` finishes the file
//! it is moving and then ends with 3 (ADR-030). From then on its `progress`
//! says what is left until that: `stop_bytes`, still to be written, and
//! `stop_steps`.
//!
//! Since v1.8 there is NTFS too (ADR-032, ADR-033): `fs` can be "NTFS", and
//! `format_sizes` has one event more. `check` warns with the code of the reason
//! if the volume can be read but not written, and `defrag` ends with that error:
//! `hibernated`, `ntfs_log` (Windows left changes in its log), `snapshots` or
//! `unsupported` (a version older than 3.0). `copy` ends with `ntfs_copy`.

pub mod args;
pub mod commands;
pub mod copy;
pub mod defrag;
pub mod disk;
pub mod exfat;
pub mod fat;
pub mod format;
mod format_ntfs;
pub mod journal;
pub mod ntfs;
pub mod out;
pub mod plat;
pub mod report;
pub mod util;
pub mod vol;

use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};

use serde_json::Value;

use out::{Link, Out, Run, EXIT_ERR};

/// Where `run` sends text for people.
pub type LogFn = Box<dyn FnMut(&str)>;

/// Options of one run besides the arguments.
#[derive(Default)]
pub struct RunOpts {
    /// Set it to stop the run safely ("Parar"; xfdefrag-json: "stop" or the
    /// end of stdin).
    pub stop: Arc<AtomicBool>,
    /// Set it to stop `defrag` once the file it is moving is in its place, so
    /// that what was copied of it is not lost (ADR-030). `stop` still stops it
    /// at once. `copy` and `format` take no notice.
    pub stop_after_file: Arc<AtomicBool>,
    /// A stop also cuts the first reading of `check`, `defrag` and `copy`,
    /// before anything is written (ADR-028): exit 3, without `info`. The
    /// v1.3.0 read it whole first, and so does the engine without this.
    pub stop_reading: bool,
    /// Text for people (the C CLI's stderr); optional, not part of the
    /// contract.
    pub log: Option<LogFn>,
}

/// Stack of the engine's thread. The C ran on the main thread's 8 MiB.
const ENGINE_STACK: usize = 16 << 20;

/// Run one command, as `xfdefrag ARGS --json` did (ADR-002): `args` without
/// the program name; every event goes to `sink`, the last one `done`.
/// Returns the exit code. A panic inside counts as a CLI that died
/// (ADR-006): no `done`, code 1.
///
/// The engine runs on a thread of its own with the run's context
/// (ADR-006); `sink` and `log` are called on the caller's thread, one item
/// at a time, and the engine waits for each.
pub fn run(args: &[String], opts: RunOpts, sink: &mut dyn FnMut(Value)) -> i32 {
    let RunOpts {
        stop,
        stop_after_file,
        stop_reading,
        mut log,
    } = opts;
    let (tx, rx) = mpsc::channel::<Out>();
    let (ack_tx, ack_rx) = mpsc::channel::<()>();
    std::thread::scope(|s| {
        let engine = std::thread::Builder::new()
            .name("xfdefrag-engine".into())
            .stack_size(ENGINE_STACK)
            .spawn_scoped(s, move || {
                let link = Link { tx, ack: ack_rx };
                out::install(Run::with_link(stop, stop_after_file, stop_reading, link));
                let rc = commands::main_cmd(args);
                // always the last event (main() in C)
                out::Event::new("done").u64("exit", rc as u64).emit();
                drop(out::uninstall());
                rc
            });
        let Ok(engine) = engine else {
            return EXIT_ERR;
        };
        // owned here, so that a panic in `sink` drops it and the engine
        // stops waiting for acknowledgements
        let ack_tx = ack_tx;
        // ends when the engine's context (and its sender) is gone, also
        // after a panic
        for o in rx {
            match o {
                Out::Event(v) => sink(v),
                Out::Log(t) => {
                    if let Some(l) = log.as_mut() {
                        l(&t);
                    }
                }
            }
            if ack_tx.send(()).is_err() {
                break;
            }
        }
        engine.join().unwrap_or(EXIT_ERR)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    fn run_collect(args: &[&str]) -> (i32, Vec<Value>, String) {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let logs = Arc::new(Mutex::new(String::new()));
        let l2 = Arc::clone(&logs);
        let opts = RunOpts {
            stop: Arc::new(AtomicBool::new(false)),
            stop_after_file: Arc::default(),
            stop_reading: false,
            log: Some(Box::new(move |t: &str| {
                if let Ok(mut s) = l2.lock() {
                    s.push_str(t);
                }
            })),
        };
        let mut ev = Vec::new();
        let rc = run(&args, opts, &mut |v| ev.push(v));
        let text = logs.lock().map(|s| s.clone()).unwrap_or_default();
        (rc, ev, text)
    }

    #[test]
    fn version_then_done() {
        let (rc, ev, _) = run_collect(&["--version"]);
        assert_eq!(rc, 0);
        assert_eq!(
            ev,
            vec![
                json!({"v":1,"event":"version","version":env!("CARGO_PKG_VERSION")}),
                json!({"v":1,"event":"done","exit":0}),
            ]
        );
    }

    #[test]
    fn usage_errors_end_with_done_2() {
        let (rc, ev, text) = run_collect(&["--bogus", "check"]);
        assert_eq!(rc, 2);
        assert_eq!(ev[0]["code"], "usage");
        assert_eq!(ev[0]["message"], "invalid option (try --help)");
        assert_eq!(ev.last(), Some(&json!({"v":1,"event":"done","exit":2})));
        assert_eq!(text, "error: invalid option (try --help)\n");

        let (rc, ev, _) = run_collect(&[]);
        assert_eq!(rc, 2);
        assert_eq!(ev[0]["message"], "--json needs a command (try --help)");

        let (rc, ev, _) = run_collect(&["defrag", "x.img"]);
        assert_eq!(rc, 2);
        assert_eq!(
            ev[0]["message"],
            "--json needs --yes (or --dry-run) to change the volume"
        );

        let (rc, ev, _) = run_collect(&["--fd", "2", "check", "x"]);
        assert_eq!(rc, 2);
        assert_eq!(
            ev[0]["message"],
            "--fd needs a file descriptor number (not 0, 1 or 2)"
        );
    }

    #[test]
    fn a_sink_that_panics_does_not_hang_the_run() {
        // the engine waits for each item to be acknowledged. If the caller dies
        // while passing one on, the engine must not wait forever
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(|| {
                run(&["--version".to_string()], RunOpts::default(), &mut |_| {
                    panic!("the sink fails")
                })
            });
            let _ = tx.send(r.is_err());
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(got, Ok(true), "run() hung after its sink panicked");
    }

    #[test]
    fn a_panic_is_a_dead_cli_without_done() {
        // resolve_targets panics on this argument in tests only. Whatever
        // panics inside the engine, the caller gets no `done` and code 1.
        let (rc, ev, _) = run_collect(&["check", args::PANIC_FOR_TEST]);
        assert!(ev.iter().all(|e| e.get("event") != Some(&json!("done"))));
        assert_eq!(rc, 1);
    }
}
