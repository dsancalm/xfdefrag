//! main.c in `--json` mode: options, commands (U4).
//!
//! `main_cmd` (options, usage errors, `--version`, choosing the command) is
//! ported by U0; the commands are U4's. Not ported (ADR-003): the
//! interactive mode, `usage()` text, signals, unmounting and mounting
//! again, `--pkexec-cwd`/`--pkexec-env` (they are invalid options now).

use crate::args::{resolve_targets, Targets};
use crate::out::{self, errcode, EXIT_OK, EXIT_USAGE};
use crate::{errmsg, vmsg};

/// `opts_t`: what the command line asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Opts {
    pub cmd: String,
    pub dev: String,
    /// copy
    pub src: String,
    /// copy: path on the volume
    pub dst: String,
    pub files: Vec<String>,
    pub dry_run: bool,
    pub yes: bool,
    pub consolidate: bool,
    pub keep_chains: bool,
    pub no_verify: bool,
    /// no effect: the engine never mounts (ADR-003)
    pub no_remount: bool,
    pub force: bool,
    pub map: bool,
    /// no effect with --json
    pub no_map: bool,
    pub all: bool,
    pub overwrite: bool,
    pub partition: i32,
    pub jdir: Option<String>,
}

// ------------------------------------------------------------------
// Commands (U4)
// ------------------------------------------------------------------

/// `cmd_check`: check/analyze/status (`map_only`: map).
fn cmd_check(_o: &Opts, _map_only: bool) -> i32 {
    todo!("U4")
}

/// `cmd_defrag`: defrag/run.
fn cmd_defrag(_o: &Opts) -> i32 {
    todo!("U4")
}

/// `cmd_recover`
fn cmd_recover(_o: &Opts) -> i32 {
    todo!("U4")
}

/// `cmd_copy`
fn cmd_copy(_o: &Opts) -> i32 {
    todo!("U4")
}

/// `cmd_list`
fn cmd_list(_o: &Opts) -> i32 {
    todo!("U4")
}

// ------------------------------------------------------------------
// Options: GNU getopt_long as glibc does it with "-f:nycvqhV"
// ------------------------------------------------------------------

const O_MAP: i32 = 1000;
const O_NOMAP: i32 = 1001;
const O_KEEP: i32 = 1002;
const O_NOVERIFY: i32 = 1003;
const O_NOREMOUNT: i32 = 1004;
const O_PART: i32 = 1005;
const O_FORCE: i32 = 1006;
const O_JDIR: i32 = 1007;
const O_ALL: i32 = 1008;
const O_OVERWRITE: i32 = 1009;
const O_JSON: i32 = 1010;
const O_FD: i32 = 1011;
const O_PKCWD: i32 = 1012;
const O_PKENV: i32 = 1013;

struct LongOpt {
    name: &'static str,
    has_arg: bool,
    val: i32,
}

const fn lo(name: &'static str, has_arg: bool, val: i32) -> LongOpt {
    LongOpt { name, has_arg, val }
}

/// main.c's table, in its order (abbreviations are matched against all of
/// it, so the pkexec ones stay, to be refused).
const LONG_OPTS: [LongOpt; 22] = [
    lo("file", true, b'f' as i32),
    lo("dry-run", false, b'n' as i32),
    lo("yes", false, b'y' as i32),
    lo("consolidate", false, b'c' as i32),
    lo("verbose", false, b'v' as i32),
    lo("quiet", false, b'q' as i32),
    lo("help", false, b'h' as i32),
    lo("version", false, b'V' as i32),
    lo("map", false, O_MAP),
    lo("no-map", false, O_NOMAP),
    lo("keep-chains", false, O_KEEP),
    lo("no-verify", false, O_NOVERIFY),
    lo("no-remount", false, O_NOREMOUNT),
    lo("partition", true, O_PART),
    lo("force", false, O_FORCE),
    lo("journal-dir", true, O_JDIR),
    lo("all", false, O_ALL),
    lo("overwrite", false, O_OVERWRITE),
    lo("json", false, O_JSON),
    lo("fd", true, O_FD),
    lo("pkexec-cwd", true, O_PKCWD),
    lo("pkexec-env", true, O_PKENV),
];

/// Short options with their argument flag ("f:nycvqhV").
fn short_opt(c: u8) -> Option<bool> {
    match c {
        b'f' => Some(true),
        b'n' | b'y' | b'c' | b'v' | b'q' | b'h' | b'V' => Some(false),
        _ => None,
    }
}

/// One result of getopt_long: Pos = 1 (a non-option, RETURN_IN_ORDER),
/// Opt(val, optarg), or Bad ('?').
#[derive(Debug, PartialEq, Eq)]
enum Got {
    Pos(String),
    Opt(i32, Option<String>),
    Bad,
}

/// getopt_long over `args` (without the program name), as glibc does with
/// a leading '-' in the option string: non-options come back in order,
/// "--" ends everything (what follows is ignored, as main.c never reads
/// it), unique prefixes of long options are accepted.
fn getopt_long(args: &[String]) -> Vec<Got> {
    let mut out = Vec::new();
    let n = args.len();
    let mut i = 0;
    while i < n {
        let a = args[i].as_str();
        if a == "--" {
            break;
        }
        if !a.starts_with('-') || a.len() == 1 {
            out.push(Got::Pos(a.to_string()));
            i += 1;
            continue;
        }
        if let Some(body) = a.strip_prefix("--") {
            i += 1;
            let (name, val) = match body.find('=') {
                Some(e) => (&body[..e], Some(&body[e + 1..])),
                None => (body, None),
            };
            let opt = match LONG_OPTS.iter().find(|o| o.name == name) {
                Some(o) => Some(o),
                None => {
                    let mut m = LONG_OPTS.iter().filter(|o| o.name.starts_with(name));
                    match (m.next(), m.next()) {
                        (Some(o), None) => Some(o),
                        _ => None, // unknown, or ambiguous
                    }
                }
            };
            let Some(o) = opt else {
                out.push(Got::Bad);
                continue;
            };
            match (o.has_arg, val) {
                (false, Some(_)) => out.push(Got::Bad),
                (false, None) => out.push(Got::Opt(o.val, None)),
                (true, Some(v)) => out.push(Got::Opt(o.val, Some(v.to_string()))),
                (true, None) => {
                    if i < n {
                        out.push(Got::Opt(o.val, Some(args[i].clone())));
                        i += 1;
                    } else {
                        out.push(Got::Bad);
                    }
                }
            }
            continue;
        }
        // a cluster of short options: "-ny", "-ffile", "-f file"
        let b = a.as_bytes();
        let mut k = 1;
        i += 1;
        while k < b.len() {
            let c = b[k];
            k += 1;
            match short_opt(c) {
                None => out.push(Got::Bad),
                Some(false) => out.push(Got::Opt(i32::from(c), None)),
                Some(true) => {
                    if k < b.len() {
                        out.push(Got::Opt(i32::from(c), Some(a[k..].to_string())));
                    } else if i < n {
                        out.push(Got::Opt(i32::from(c), Some(args[i].clone())));
                        i += 1;
                    } else {
                        out.push(Got::Bad);
                    }
                    break;
                }
            }
        }
    }
    out
}

/// `strtol(s, &end, 10)` accepted only whole and in range of a long: None
/// where main.c sees errno, no digits, or characters after them.
fn strtol(s: &str) -> Option<i64> {
    let t = s.trim_start_matches([' ', '\t', '\n', '\x0B', '\x0C', '\r']);
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut v: i128 = 0;
    for c in digits.bytes() {
        v = v * 10 + i128::from(c - b'0');
        if v > i128::from(i64::MAX) + 1 {
            return None; // ERANGE
        }
    }
    let v = if neg { -v } else { v };
    i64::try_from(v).ok()
}

/// `reorder_file_args`: "-f -n FILE" means "-n -f FILE": options between
/// -f and its PATH move before -f, with the argument of one that takes one.
/// `args` has no program name (C's argv[1..]).
fn reorder_file_args(args: &mut [String]) {
    let argc = args.len();
    let mut i = 0;
    while i + 1 < argc {
        if args[i] == "--" {
            return;
        }
        if args[i] != "-f" && args[i] != "--file" {
            i += 1;
            continue;
        }
        let mut k = i + 1; // first token after -f
        while k < argc
            && args[k].starts_with('-')
            && args[k].len() > 1
            && args[k] != "--"
            && !std::path::Path::new(&args[k]).exists()
        {
            let takes_arg = matches!(
                args[k].as_str(),
                "--partition"
                    | "--journal-dir"
                    | "--fd"
                    | "--pkexec-cwd"
                    | "--pkexec-env"
                    | "-f"
                    | "--file"
            );
            k += if takes_arg && k + 1 < argc { 2 } else { 1 };
        }
        if k == i + 1 {
            i += 1;
            continue;
        }
        // rotate args[i .. k-1] so that the -f goes last
        args[i..k].rotate_left(1);
        i = k;
    }
}

/// -h, -V and errors end the parsing: the first one met wins.
fn set_first(first: &mut First, f: First) {
    if *first == First::Go {
        *first = f;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum First {
    Go,
    Help,
    Version,
    BadOpt,
    BadFd,
    BadPart,
}

/// `main_cmd`: parse the arguments (without the program name) and run the
/// command. The exit code (EXIT_*). Always `--json` (ADR-003).
pub fn main_cmd(argv: &[String]) -> i32 {
    let mut args = argv.to_vec();
    let mut o = Opts::default();
    reorder_file_args(&mut args);
    // allow options before and after the command and arguments
    let mut pos: Vec<String> = Vec::new();
    // -h, -V and errors end the parsing, the first one met wins
    let mut first = First::Go;
    for g in getopt_long(&args) {
        let (c, optarg) = match g {
            Got::Pos(p) => {
                pos.push(p);
                continue;
            }
            Got::Bad => {
                set_first(&mut first, First::BadOpt);
                continue;
            }
            Got::Opt(c, a) => (c, a.unwrap_or_default()),
        };
        match c {
            c if c == i32::from(b'f') => o.files.push(optarg),
            c if c == i32::from(b'n') => o.dry_run = true,
            c if c == i32::from(b'y') => o.yes = true,
            c if c == i32::from(b'c') => o.consolidate = true,
            c if c == i32::from(b'v') => out::with_run(|r| r.verbose += 1),
            c if c == i32::from(b'q') => out::with_run(|r| r.quiet = true),
            c if c == i32::from(b'h') => set_first(&mut first, First::Help),
            c if c == i32::from(b'V') => set_first(&mut first, First::Version),
            O_MAP => o.map = true,
            O_NOMAP => o.no_map = true,
            O_KEEP => o.keep_chains = true,
            O_NOVERIFY => o.no_verify = true,
            O_NOREMOUNT => o.no_remount = true,
            O_PART => match strtol(&optarg) {
                Some(n) if (1..=i64::from(i32::MAX)).contains(&n) => o.partition = n as i32,
                _ => set_first(&mut first, First::BadPart),
            },
            O_FORCE => o.force = true,
            O_JDIR => o.jdir = Some(optarg),
            O_ALL => o.all = true,
            O_OVERWRITE => o.overwrite = true,
            O_JSON => {} // always on
            O_FD => match strtol(&optarg) {
                Some(fd) if (3..=i64::from(i32::MAX)).contains(&fd) => {
                    out::with_run(|r| r.fd = fd as i32)
                }
                _ => set_first(&mut first, First::BadFd),
            },
            // the run as root through pkexec is not ported (ADR-003)
            _ => set_first(&mut first, First::BadOpt),
        }
    }
    if first == First::BadOpt {
        errcode("usage");
        errmsg!("invalid option (try --help)\n");
        return EXIT_USAGE;
    }
    if first == First::BadFd || first == First::BadPart {
        errcode("usage");
        if first == First::BadFd {
            errmsg!("--fd needs a file descriptor number (not 0, 1 or 2)\n");
        } else {
            errmsg!("--partition needs a partition number\n");
        }
        return EXIT_USAGE;
    }
    if first == First::Help {
        return EXIT_OK; // usage() is not ported (ADR-003)
    }
    if first == First::Version {
        out::Event::new("version")
            .str("version", env!("CARGO_PKG_VERSION"))
            .emit();
        return EXIT_OK;
    }
    if pos.is_empty() && o.files.is_empty() {
        errcode("usage");
        errmsg!("--json needs a command (try --help)\n");
        return EXIT_USAGE;
    }

    // The command word is optional: "xfdefrag FILE" means defrag.
    const CMDS: [&str; 9] = [
        "list", "check", "analyze", "status", "map", "defrag", "run", "copy", "recover",
    ];
    let mut argi = 0;
    o.cmd = "defrag".to_string();
    if let Some(p0) = pos.first() {
        if CMDS.contains(&p0.as_str()) {
            o.cmd = p0.clone();
            argi = 1;
        }
    }
    let cmd_args = &pos[argi..];
    // --json reads "stop" from stdin, so it cannot ask for confirmation
    if !o.yes && !o.dry_run && (o.cmd == "defrag" || o.cmd == "run") {
        errcode("usage");
        errmsg!("--json needs --yes (or --dry-run) to change the volume\n");
        return EXIT_USAGE;
    }
    if o.dry_run && o.cmd == "recover" {
        errcode("usage");
        errmsg!("recover has no --dry-run; 'xfdefrag check' tells whether a run was interrupted\n");
        return EXIT_USAGE;
    }

    if o.cmd == "list" {
        return cmd_list(&o);
    }

    let mut t = Targets {
        files: std::mem::take(&mut o.files),
        ..Targets::default()
    };
    let tr = resolve_targets(&o.cmd, cmd_args, &mut t);
    if tr != 0 {
        return tr;
    }
    o.dev = t.dev;
    o.src = t.src;
    o.dst = t.dst;
    o.files = t.files;
    if o.cmd == "copy" {
        return cmd_copy(&o);
    }
    vmsg!(
        "Volume {}{}\n",
        o.dev,
        if o.files.is_empty() {
            ""
        } else {
            ", selected files only"
        }
    );
    match o.cmd.as_str() {
        "check" | "analyze" | "status" => cmd_check(&o, false),
        "map" => cmd_check(&o, true),
        "defrag" | "run" => cmd_defrag(&o),
        "recover" => cmd_recover(&o),
        _ => {
            errcode("usage");
            errmsg!("unknown command '{}' (try --help)\n", o.cmd);
            EXIT_USAGE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn opt(c: u8, a: Option<&str>) -> Got {
        Got::Opt(i32::from(c), a.map(str::to_string))
    }

    #[test]
    fn getopt_returns_positionals_in_order_and_stops_at_dashdash() {
        let g = getopt_long(&s(&["check", "-ny", "img", "--", "-x", "more"]));
        assert_eq!(
            g,
            vec![
                Got::Pos("check".into()),
                opt(b'n', None),
                opt(b'y', None),
                Got::Pos("img".into())
            ]
        );
        // "-" alone is a non-option
        assert_eq!(getopt_long(&s(&["-"])), vec![Got::Pos("-".into())]);
    }

    #[test]
    fn getopt_takes_option_arguments_every_gnu_way() {
        assert_eq!(getopt_long(&s(&["-fa"])), vec![opt(b'f', Some("a"))]);
        assert_eq!(
            getopt_long(&s(&["-nf", "-y"])),
            vec![opt(b'n', None), opt(b'f', Some("-y"))]
        );
        assert_eq!(getopt_long(&s(&["--file=x"])), vec![opt(b'f', Some("x"))]);
        assert_eq!(
            getopt_long(&s(&["--file", "x"])),
            vec![opt(b'f', Some("x"))]
        );
        assert_eq!(getopt_long(&s(&["-f"])), vec![Got::Bad]);
        assert_eq!(getopt_long(&s(&["--fd"])), vec![Got::Bad]);
        assert_eq!(getopt_long(&s(&["--yes=1"])), vec![Got::Bad]);
    }

    #[test]
    fn getopt_accepts_unique_prefixes_only() {
        assert_eq!(getopt_long(&s(&["--vers"])), vec![opt(b'V', None)]);
        assert_eq!(getopt_long(&s(&["--a"])), vec![Got::Opt(O_ALL, None)]);
        // verbose/version, no-map/no-verify/no-remount, file/force/fd
        assert_eq!(getopt_long(&s(&["--ver"])), vec![Got::Bad]);
        assert_eq!(getopt_long(&s(&["--no"])), vec![Got::Bad]);
        assert_eq!(
            getopt_long(&s(&["--f", "x"])),
            vec![Got::Bad, Got::Pos("x".into())]
        );
        // an exact name wins over longer ones it prefixes
        assert_eq!(getopt_long(&s(&["--map"])), vec![Got::Opt(O_MAP, None)]);
        assert_eq!(getopt_long(&s(&["--bogus"])), vec![Got::Bad]);
        // an unknown short option does not stop its cluster
        assert_eq!(getopt_long(&s(&["-xn"])), vec![Got::Bad, opt(b'n', None)]);
    }

    #[test]
    fn strtol_needs_a_whole_number() {
        assert_eq!(strtol("3"), Some(3));
        assert_eq!(strtol(" +7"), Some(7));
        assert_eq!(strtol("-2"), Some(-2));
        assert_eq!(strtol("3x"), None);
        assert_eq!(strtol(""), None);
        assert_eq!(strtol("-"), None);
        assert_eq!(strtol("99999999999999999999"), None);
        assert_eq!(strtol("-9223372036854775808"), Some(i64::MIN));
    }

    #[test]
    fn file_option_moves_after_the_options_it_swallowed() {
        let mut a = s(&["defrag", "-f", "-n", "--partition", "2", "/a.txt", "img"]);
        reorder_file_args(&mut a);
        assert_eq!(
            a,
            s(&["defrag", "-n", "--partition", "2", "-f", "/a.txt", "img"])
        );
        // nothing to move
        let mut b = s(&["-f", "/a", "img"]);
        reorder_file_args(&mut b);
        assert_eq!(b, s(&["-f", "/a", "img"]));
    }
}
