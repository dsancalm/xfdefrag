//! args.c: what the arguments of a command name (U1).

/// `targets_t`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Targets {
    /// the DEVICE or image
    pub dev: String,
    /// copy: the file to copy
    pub src: String,
    /// copy: the path on the volume
    pub dst: String,
    /// in: the -f paths; out: those and the paths given as arguments, as
    /// paths within the volume
    pub files: Vec<String>,
}

/// `resolve_targets`: resolve the arguments `args` of `cmd` ("copy": FILE
/// DEST; the others: a DEVICE and paths) into `t`. 0, or EXIT_USAGE (said).
pub fn resolve_targets(_cmd: &str, _args: &[String], _t: &mut Targets) -> i32 {
    todo!("U1")
}
