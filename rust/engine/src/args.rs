//! args.c: what the arguments of a command name (U1): the DEVICE (or
//! image), and the files or the copy destination on it, given in any of the
//! ways the user may: a device node, an image, DEVICE:/PATH, or paths on a
//! mounted drive as this computer shows them. The system is asked through
//! plat_volume_of, plat_device_of, plat_partition_of and plat_fstype_of
//! only, so the rules are tested against a fake platform (tests below).

use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::FileTypeExt;
use std::path::Path;

use crate::errmsg;
use crate::out::{errcode, json_text, EXIT_USAGE};
#[cfg(not(test))]
use crate::plat::{plat_device_of, plat_fstype_of, plat_partition_of, plat_volume_of};
use crate::vol::{vol_probe, FS_UNKNOWN};
#[cfg(test)]
use fake::{plat_device_of, plat_fstype_of, plat_partition_of, plat_volume_of};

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

/// `PATH_MAX` (<limits.h>): the size of C's path buffers.
const PATH_MAX: usize = libc::PATH_MAX as usize;
/// The size of C's device buffers (`dev`, `tdev`, `sdev`, `pre`).
const DEV_SIZE: usize = 1024;

/// What `snprintf(buf, n, "%s", s)` keeps of `s`: its first `n - 1` bytes.
fn cut(s: &[u8], n: usize) -> String {
    json_text(&s[..s.len().min(n.saturating_sub(1))])
}

/// `realpath(p, buf)` into a buffer of PATH_MAX bytes: the path, or errno.
fn realpath(p: &[u8]) -> Result<Vec<u8>, i32> {
    match std::fs::canonicalize(Path::new(std::ffi::OsStr::from_bytes(p))) {
        Ok(r) if r.as_os_str().len() < PATH_MAX => Ok(r.into_os_string().into_vec()),
        Ok(_) => Err(libc::ENAMETOOLONG),
        Err(e) => Err(e.raw_os_error().unwrap_or(libc::EIO)),
    }
}

/// `stat(p, &st) == 0`
fn stat(p: &str) -> Option<std::fs::Metadata> {
    std::fs::metadata(p).ok()
}

/// "/Volumes/MYDRIVE/a/b.img" (or a relative path) on a mounted FAT/exFAT
/// volume -> its device node and "/a/b.img". With `may_not_exist` the last
/// component need not exist yet (copy destinations).
fn on_mounted_volume(path: &str, may_not_exist: bool) -> Option<(String, String)> {
    if path.starts_with("/dev/") {
        return None;
    }
    let pb = path.as_bytes();
    let real: Vec<u8>;
    let probe: Vec<u8>; // the nearest existing ancestor
    match realpath(pb) {
        Ok(r) => {
            probe = r.clone();
            real = r;
        }
        Err(e) => {
            if !may_not_exist || e != libc::ENOENT {
                return None;
            }
            // the nearest folder that exists, then the missing rest as given
            // (copy_into then says which folder is missing)
            let mut parent = pb[..pb.len().min(PATH_MAX - 1)].to_vec();
            let (rp, rest) = loop {
                let slash = parent.iter().rposition(|&c| c == b'/');
                let rest = &pb[slash.map_or(0, |s| s + 1)..];
                match slash {
                    Some(0) => parent.truncate(1),
                    Some(s) => parent.truncate(s),
                    None => parent = b".".to_vec(),
                }
                match realpath(&parent) {
                    Ok(rp) => break (rp, rest),
                    Err(e) => {
                        if e != libc::ENOENT || slash.is_none() || slash == Some(0) {
                            return None;
                        }
                    }
                }
            };
            let mut r = rp.clone();
            if rp.last() != Some(&b'/') {
                r.push(b'/');
            }
            r.extend_from_slice(rest);
            if r.len() >= PATH_MAX {
                return None;
            }
            real = r;
            probe = rp;
        }
    }
    // a path that is not UTF-8 cannot be asked about (and is on no mount
    // a String can name)
    let probe = String::from_utf8(probe).ok()?;
    let (mut dev, mut mnt, mut root) = (String::new(), String::new(), String::new());
    if !plat_volume_of(&probe, &mut dev, &mut mnt, &mut root) {
        return None;
    }
    let dev = cut(dev.as_bytes(), DEV_SIZE);
    let mnt = cut(mnt.as_bytes(), PATH_MAX);
    let root = cut(root.as_bytes(), PATH_MAX);
    let ml = mnt.len();
    if !real.starts_with(mnt.as_bytes()) || real.get(ml).is_some_and(|&c| c != b'/') {
        return None;
    }
    // a folder of the volume mounted there (bind mount): the path goes through it
    if root != "/" {
        let mut rel = root.into_bytes();
        rel.extend_from_slice(&real[ml..]);
        if rel.len() >= PATH_MAX {
            return None;
        }
        return Some((dev, json_text(&rel)));
    }
    let rel = if real.len() > ml { &real[ml..] } else { b"/" };
    Some((dev, cut(rel, PATH_MAX)))
}

/// A path that exists on this computer but not on a FAT/exFAT volume, and
/// is not a disk image either: explain instead of failing obscurely later.
fn not_fat_hint(path: &str) -> bool {
    if path.starts_with("/dev/") {
        return false;
    }
    let Some(st) = stat(path) else {
        return false;
    };
    if st.is_file() {
        let mut b = [0u8; 4096];
        let mut got = 0;
        if let Ok(mut f) = File::open(path) {
            // fread: until the buffer is full, the end or an error
            while got < b.len() {
                match f.read(&mut b[got..]) {
                    Ok(0) => break,
                    Ok(k) => got += k,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        }
        if got == b.len() && (vol_probe(&b) != FS_UNKNOWN || (b[510] == 0x55 && b[511] == 0xAA)) {
            return false; // a disk image
        }
    } else if !st.is_dir() {
        return false;
    }
    let mut fst = String::new();
    if !plat_fstype_of(path, &mut fst) {
        return false;
    }
    let fst = cut(fst.as_bytes(), 64);
    let fat = fst == "vfat" || fst == "msdos" || fst == "exfat";
    errcode(if fat { "usage" } else { "not_fat" }); // on FAT, the fix is to give its DEVICE
    if fat {
        errmsg!(
            "{path} is on a FAT/exFAT drive mounted in a way XFDefrag cannot use; give its \
             DEVICE instead (see xfdefrag list)\n"
        );
    } else if st.is_file() {
        errmsg!(
            "{path} is not a FAT/exFAT disk image, and the drive it is on is formatted \
             \"{fst}\".\n       XFDefrag works only on FAT and exFAT drives.\n"
        );
    } else {
        errmsg!(
            "{path} is on a drive formatted \"{fst}\"; XFDefrag works only on FAT and exFAT \
             drives.\n"
        );
    }
    true
}

/// Could this argument be the DEVICE (a device node, an image file, or a
/// macOS name like disk4s1)? Otherwise it is a path inside the volume.
fn device_like(a: &str) -> bool {
    if a.starts_with("/dev/") || stat(a).is_some() {
        return true;
    }
    let a = a.strip_prefix('r').unwrap_or(a).as_bytes();
    a.starts_with(b"disk") && a.get(4).is_some_and(u8::is_ascii_digit)
}

/// "/dev/rdisk4s1", "/dev/disk4s1" and "disk4s1" name the same device, and
/// so do two nodes of one device (/dev/disk/by-label/USB and /dev/sdb1)
fn same_device(a: &str, b: &str) -> bool {
    if let (Some(sa), Some(sb)) = (stat(a), stat(b)) {
        let (ta, tb) = (sa.file_type(), sb.file_type());
        if ((ta.is_block_device() && tb.is_block_device())
            || (ta.is_char_device() && tb.is_char_device()))
            && std::os::unix::fs::MetadataExt::rdev(&sa)
                == std::os::unix::fs::MetadataExt::rdev(&sb)
        {
            return true;
        }
    }
    let bare = |s: &str| -> String {
        let s = s.strip_prefix("/dev/").unwrap_or(s);
        match s.strip_prefix('r') {
            Some(t) if t.starts_with("disk") => t.to_string(),
            _ => s.to_string(),
        }
    };
    bare(a) == bare(b)
}

/// A host path on a partition of the whole disk given as DEVICE
fn on_partition(path: &str, part: &str, disk: &str) -> i32 {
    errcode("usage");
    errmsg!(
        "{path} is on {part}, a partition of {disk}; give that partition or the path inside \
         the volume\n"
    );
    EXIT_USAGE
}

/// `resolve_targets`: resolve the arguments `args` of `cmd` ("copy": FILE
/// DEST; the others: a DEVICE and paths) into `t`. 0, or EXIT_USAGE (said).
pub fn resolve_targets(cmd: &str, args: &[String], t: &mut Targets) -> i32 {
    #[cfg(test)]
    if args.first().map(String::as_str) == Some(PANIC_FOR_TEST) {
        panic!("a test asked resolve_targets to panic");
    }
    if cmd == "copy" {
        if args.len() != 2 {
            errcode("usage");
            errmsg!(
                "usage: xfdefrag copy FILE DEVICE:/PATH   or   xfdefrag copy FILE \
                 /Volumes/MYDRIVE/PATH\n       (Linux: /media/USER/MYDRIVE/PATH)\n"
            );
            return EXIT_USAGE;
        }
        let a1 = args[1].as_str();
        let colon = a1.find(":/");
        // DEVICE:/PATH first: "disk4s1:/x" or "a.img:/x" is not a path that
        // does not exist yet in the current folder
        let mut dev_form = colon.is_some_and(|c| c < DEV_SIZE);
        if let Some(c) = colon.filter(|_| dev_form) {
            let pre = &a1[..c];
            dev_form = device_like(pre) && !stat(pre).is_some_and(|st| st.is_dir());
        }
        let dev;
        let mounted = if dev_form {
            None
        } else {
            on_mounted_volume(a1, true)
        };
        if let Some((d, rel)) = mounted {
            dev = d;
            t.dst = rel;
        } else if let Some(c) = colon {
            dev = cut(&a1.as_bytes()[..c], DEV_SIZE);
            t.dst = a1[c + 1..].to_string();
        } else {
            if not_fat_hint(a1) {
                return EXIT_USAGE;
            }
            errcode("usage");
            errmsg!(
                "destination must be a path on a mounted FAT/exFAT drive (macOS: \
                 /Volumes/MYDRIVE/...,\n       Linux: /media/USER/MYDRIVE/...) or look like \
                 DEVICE:/path/on/volume\n"
            );
            return EXIT_USAGE;
        }
        // the drive is unmounted before the source is read: every volume of
        // it, whatever its file system
        let a0 = args[0].as_str();
        let mut sdev = String::new();
        if plat_device_of(a0, &mut sdev) {
            let sdev = cut(sdev.as_bytes(), DEV_SIZE);
            if same_device(&sdev, &dev) || plat_partition_of(&sdev, &dev) {
                errcode("source_on_dest");
                if on_mounted_volume(a0, false).is_some() {
                    errmsg!(
                        "{a0} is on the destination drive; use xfdefrag defrag -f PATH to \
                         put it in one piece\n"
                    );
                } else {
                    // defrag -f takes only FAT/exFAT
                    errmsg!(
                        "{a0} is on another partition of the destination drive, which is \
                         unmounted before the copy; copy it to another drive first\n"
                    );
                }
                return EXIT_USAGE;
            }
        }
        t.dev = dev;
        t.src = a0.to_string();
        return 0;
    }

    // Arguments: one DEVICE (or image), and/or files and folders on a
    // mounted drive, given as they appear on this computer (e.g. dragged in
    // from Finder). -f also takes paths within the volume.
    let mut dev = String::new();
    let nuser = t.files.len();
    let mut dev_given = false; // then -f paths not on it are inside the volume
    let mut dev_path: Option<&str> = None; // the path dev was taken from
    for a in args {
        let a = a.as_str();
        if let Some((tdev, rel)) = on_mounted_volume(a, false) {
            if !dev.is_empty() && !same_device(&dev, &tdev) {
                if plat_partition_of(&tdev, &dev) {
                    return on_partition(a, &tdev, &dev);
                }
                errcode("usage");
                errmsg!("{a} is not on {dev}\n");
                return EXIT_USAGE;
            }
            if dev.is_empty() {
                dev_path = Some(a);
            }
            dev = tdev;
            if rel != "/" {
                t.files.push(rel);
            }
            continue;
        }
        if !device_like(a) {
            // not a path on this computer: a path inside the volume
            t.files.push(a.to_string());
            continue;
        }
        if not_fat_hint(a) {
            return EXIT_USAGE;
        }
        dev_given = true;
        if !dev.is_empty() {
            if same_device(&dev, a) {
                continue; // the drive of a path given before it
            }
            if let Some(dp) = dev_path.filter(|_| plat_partition_of(&dev, a)) {
                return on_partition(dp, &dev, a);
            }
            errcode("usage");
            errmsg!("more than one device given ({dev}, {a})\n");
            return EXIT_USAGE;
        }
        dev = cut(a.as_bytes(), DEV_SIZE);
    }
    for i in 0..nuser {
        let on = on_mounted_volume(&t.files[i], false);
        if let Some((tdev, _)) = &on {
            if dev_given && plat_partition_of(tdev, &dev) {
                // as the positional form
                return on_partition(&t.files[i], tdev, &dev);
            }
        }
        let (tdev, rel) = match on {
            Some((tdev, rel)) if !dev_given || same_device(&dev, &tdev) => (tdev, rel),
            _ => {
                let f = t.files[i].as_str();
                if !dev_given && f.starts_with('/') && Path::new(f).exists() && not_fat_hint(f) {
                    return EXIT_USAGE;
                }
                continue; // a path within the volume
            }
        };
        if dev.is_empty() {
            dev = tdev;
        } else if !same_device(&dev, &tdev) {
            errcode("usage");
            errmsg!("{} is not on {dev}\n", t.files[i]);
            return EXIT_USAGE;
        }
        t.files[i] = rel;
    }
    if dev.is_empty() {
        errcode("usage");
        errmsg!("'{cmd}' needs a DEVICE, or a file on a mounted drive (try --help)\n");
        return EXIT_USAGE;
    }
    t.dev = dev;
    0
}

/// `resolve_targets` panics on this first argument in this crate's tests
/// (lib.rs: a panic is a dead CLI).
#[cfg(test)]
pub(crate) const PANIC_FOR_TEST: &str = "\u{1}panic";

/// A fake platform for the tests, as tests/unit/fake_plat.c: the questions
/// args.c asks are answered from a table of mounts a test sets up on its
/// thread. With no fake mounts (other modules' tests, run()'s own thread)
/// the real platform answers.
#[cfg(test)]
mod fake {
    use std::cell::RefCell;

    thread_local! {
        static MOUNTS: RefCell<Vec<(String, String, String)>> = const { RefCell::new(Vec::new()) };
    }

    pub fn fake_mount(mnt: &str, dev: &str, fstype: &str) {
        MOUNTS.with(|m| m.borrow_mut().push((mnt.into(), dev.into(), fstype.into())));
    }

    pub fn fake_clear() {
        MOUNTS.with(|m| m.borrow_mut().clear());
    }

    fn active() -> bool {
        MOUNTS.with(|m| !m.borrow().is_empty())
    }

    /// The mount holding path: the longest mount point it starts with.
    fn mount_of(path: &str) -> Option<(String, String, String)> {
        MOUNTS.with(|m| {
            m.borrow()
                .iter()
                .filter(|(mnt, _, _)| {
                    path.starts_with(mnt.as_str())
                        && matches!(path.as_bytes().get(mnt.len()), None | Some(b'/'))
                })
                .max_by_key(|(mnt, _, _)| mnt.len())
                .cloned()
        })
    }

    fn real(path: &str) -> Option<String> {
        std::fs::canonicalize(path)
            .ok()
            .and_then(|p| p.into_os_string().into_string().ok())
    }

    pub fn plat_volume_of(
        path: &str,
        dev: &mut String,
        mnt: &mut String,
        root: &mut String,
    ) -> bool {
        if !active() {
            return crate::plat::plat_volume_of(path, dev, mnt, root);
        }
        match mount_of(path) {
            Some((m, d, f)) if f == "vfat" || f == "exfat" => {
                *dev = d;
                *mnt = m;
                *root = "/".into();
                true
            }
            _ => false,
        }
    }

    pub fn plat_device_of(path: &str, dev: &mut String) -> bool {
        if !active() {
            return crate::plat::plat_device_of(path, dev);
        }
        match real(path).and_then(|r| mount_of(&r)) {
            Some((_, d, _)) => {
                *dev = d;
                true
            }
            None => false,
        }
    }

    /// /dev/sdb1 is a partition of /dev/sdb
    pub fn plat_partition_of(part: &str, disk: &str) -> bool {
        if !active() {
            return crate::plat::plat_partition_of(part, disk);
        }
        part.starts_with(disk)
            && part
                .as_bytes()
                .get(disk.len())
                .is_some_and(|c| (b'1'..=b'9').contains(c))
    }

    pub fn plat_fstype_of(path: &str, out: &mut String) -> bool {
        if !active() {
            return crate::plat::plat_fstype_of(path, out);
        }
        match real(path).and_then(|r| mount_of(&r)) {
            Some((_, _, f)) => {
                *out = f;
                true
            }
            None => false,
        }
    }
}

/// tests/unit/args.c: every way of naming the drive and the files on it
/// must lead to the same device and paths within the volume, and a mix
/// that names two drives, or a copy whose source would vanish when the
/// destination is unmounted, must be refused before anything is opened.
/// The mounts are fake (`fake`); the files are real, in a temporary folder,
/// because args.c looks at them with stat and realpath.
#[cfg(test)]
mod tests {
    use super::fake::{fake_clear, fake_mount};
    use super::*;
    use crate::out::{install, uninstall, Out, Run};
    use serde_json::Value;

    /// A temporary folder with the tree of tests/unit/args.c, removed when
    /// dropped.
    struct Tree(String);

    impl Tree {
        fn new(tag: &str) -> Tree {
            let base =
                std::env::temp_dir().join(format!("xfdefrag-args-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            for d in ["usb/dir", "usb2", "home", "other"] {
                std::fs::create_dir_all(base.join(d)).expect("mkdir");
            }
            for f in ["usb/dir/a.txt", "usb2/b.txt", "home/src.bin", "other/f.bin"] {
                std::fs::write(base.join(f), b"").expect("touch");
            }
            let t = std::fs::canonicalize(&base).expect("realpath");
            Tree(t.into_os_string().into_string().expect("utf-8 temp dir"))
        }

        fn p(&self, rel: &str) -> String {
            format!("{}/{rel}", self.0)
        }

        /// tests/unit/args.c's fake mounts
        fn mount(&self) {
            fake_clear();
            fake_mount(&self.p("usb"), "/dev/sdb1", "vfat");
            fake_mount(&self.p("usb2"), "/dev/sdc1", "exfat");
            fake_mount(&self.p("other"), "/dev/sdb2", "ext4");
            fake_mount(&self.p("home"), "/dev/sda2", "ext4");
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            fake_clear();
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// resolve_targets with its --json events
    fn resolve(cmd: &str, args: &[&str], files: &[&str]) -> (i32, Targets, Vec<Value>) {
        install(Run::default());
        let mut t = Targets {
            files: files.iter().map(|s| s.to_string()).collect(),
            ..Targets::default()
        };
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let r = resolve_targets(cmd, &args, &mut t);
        let ev = uninstall()
            .map(|r| r.captured)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|o| match o {
                Out::Event(v) => Some(v),
                Out::Log(_) => None,
            })
            .collect();
        (r, t, ev)
    }

    /// Refused as a usage error with this code, and the message holds `has`.
    fn refused(got: &(i32, Targets, Vec<Value>), code: &str, has: &str) {
        let (r, _, ev) = got;
        assert_eq!(*r, EXIT_USAGE, "{ev:?}");
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0]["event"], "error");
        assert_eq!(ev[0]["code"], code, "{ev:?}");
        let m = ev[0]["message"].as_str().unwrap_or_default();
        assert!(m.contains(has), "{m}");
    }

    fn ok(got: &(i32, Targets, Vec<Value>)) -> &Targets {
        assert_eq!(got.0, 0, "{:?}", got.2);
        assert!(got.2.is_empty(), "{:?}", got.2);
        &got.1
    }

    #[test]
    fn every_way_of_naming_a_drive_gives_one_device_and_volume_paths() {
        let tr = Tree::new("defrag");
        tr.mount();
        let a = tr.p("usb/dir/a.txt");

        // a file as this computer shows it is the same as DEVICE + its path
        // in the volume: what the GUI and a drag from Finder pass
        let g = resolve("defrag", &[&a], &[]);
        assert_eq!(ok(&g).dev, "/dev/sdb1");
        assert_eq!(g.1.files, ["/dir/a.txt"]);

        // the mount point itself names the whole volume, no file selected
        let g = resolve("defrag", &[&tr.p("usb")], &[]);
        assert_eq!(ok(&g).dev, "/dev/sdb1");
        assert!(g.1.files.is_empty());

        // after a DEVICE, a path that is not on this computer is inside the volume
        let g = resolve("defrag", &["/dev/sdb1", "/no/such/dir"], &[]);
        assert_eq!(ok(&g).dev, "/dev/sdb1");
        assert_eq!(g.1.files, ["/no/such/dir"]);

        // -f takes a path on this computer too, and gives the device
        let g = resolve("defrag", &[], &[&a]);
        assert_eq!(ok(&g).dev, "/dev/sdb1");
        assert_eq!(g.1.files, ["/dir/a.txt"]);

        // -f paths keep their place before the positional ones
        let g = resolve("defrag", &[&a, "/x"], &["/y"]);
        assert_eq!(ok(&g).files, ["/y", "/dir/a.txt", "/x"]);

        // the drive of a path, then the same drive by name: one device
        let g = resolve("defrag", &[&a, "/dev/sdb1"], &[]);
        assert_eq!(ok(&g).dev, "/dev/sdb1");
        assert_eq!(g.1.files.len(), 1);

        // two drives in one command: refused, never half of it done
        let b = tr.p("usb2/b.txt");
        refused(
            &resolve("defrag", &[&a, &b], &[]),
            "usage",
            &format!("{b} is not on /dev/sdb1"),
        );
        refused(
            &resolve("defrag", &["/dev/sdb1", "/dev/sdc1"], &[]),
            "usage",
            "more than one device given (/dev/sdb1, /dev/sdc1)",
        );

        // the whole disk, and a file on one of its partitions: the user must
        // say which, or the disk's partition table would be read as a volume
        let part = format!(
            "{a} is on /dev/sdb1, a partition of /dev/sdb; give that partition or the path \
             inside the volume"
        );
        refused(&resolve("defrag", &["/dev/sdb", &a], &[]), "usage", &part);
        refused(&resolve("defrag", &[&a, "/dev/sdb"], &[]), "usage", &part);
        refused(&resolve("defrag", &["/dev/sdb"], &[&a]), "usage", &part);

        // a folder on a drive that is not FAT: said why, not "not found" later
        refused(
            &resolve("check", &[&tr.p("home")], &[]),
            "not_fat",
            &format!(
                "{} is on a drive formatted \"ext4\"; XFDefrag works only on FAT and exFAT \
                 drives.",
                tr.p("home")
            ),
        );
        // ... and a file there that is no disk image
        refused(
            &resolve("check", &[&tr.p("home/src.bin")], &[]),
            "not_fat",
            "is not a FAT/exFAT disk image, and the drive it is on is formatted \"ext4\".\n       \
             XFDefrag works only on FAT and exFAT drives.",
        );
        // -f with an absolute path that exists off any FAT drive, no DEVICE
        refused(
            &resolve("check", &[], &[&tr.p("home")]),
            "not_fat",
            "formatted \"ext4\"",
        );

        // nothing that names a drive
        refused(
            &resolve("check", &["/no/such/file"], &[]),
            "usage",
            "'check' needs a DEVICE, or a file on a mounted drive (try --help)",
        );
    }

    #[test]
    fn copy_needs_a_destination_on_a_drive_other_than_the_source() {
        let tr = Tree::new("copy");
        tr.mount();
        let src = tr.p("home/src.bin");

        // the destination as this computer shows it, even a file that does
        // not exist yet
        let g = resolve("copy", &[&src, &tr.p("usb/dir/new.bin")], &[]);
        let t = ok(&g);
        assert_eq!(
            (t.dev.as_str(), t.dst.as_str()),
            ("/dev/sdb1", "/dir/new.bin")
        );
        assert_eq!(t.src, src);
        // ... also in a folder that does not exist yet (copy_into says so)
        let g = resolve("copy", &[&src, &tr.p("usb/new/dir/x.bin")], &[]);
        assert_eq!(ok(&g).dst, "/new/dir/x.bin");

        // DEVICE:/PATH, and IMG:/PATH
        let g = resolve("copy", &[&src, "/dev/sdc1:/x/y.bin"], &[]);
        let t = ok(&g);
        assert_eq!((t.dev.as_str(), t.dst.as_str()), ("/dev/sdc1", "/x/y.bin"));
        let g = resolve("copy", &[&src, &format!("{src}:/x")], &[]);
        assert_eq!((g.1.dev.as_str(), g.1.dst.as_str()), (src.as_str(), "/x"));
        // an image that does not exist is still DEVICE:/PATH (disk_open says so)
        let g = resolve("copy", &[&src, "/no/such.img:/x"], &[]);
        assert_eq!(
            (ok(&g).dev.as_str(), g.1.dst.as_str()),
            ("/no/such.img", "/x")
        );

        // a folder named like DEVICE:/ in the current folder is a folder, not
        // a device (img.img:/ would be an image)
        let g = resolve("copy", &[&src, &tr.p("usb/dir:/z")], &[]);
        let t = ok(&g);
        assert_eq!((t.dev.as_str(), t.dst.as_str()), ("/dev/sdb1", "/dir:/z"));

        // the source on the destination drive would be unmounted before it
        // is read
        refused(
            &resolve("copy", &[&tr.p("usb/dir/a.txt"), "/dev/sdb1:/a2.txt"], &[]),
            "source_on_dest",
            "is on the destination drive; use xfdefrag defrag -f PATH to put it in one piece",
        );
        // ... and so would one on another partition of the same disk
        refused(
            &resolve("copy", &[&tr.p("other/f.bin"), "/dev/sdb:/f.bin"], &[]),
            "source_on_dest",
            "is on another partition of the destination drive, which is unmounted before the \
             copy; copy it to another drive first",
        );

        // a destination that is neither on a FAT drive nor DEVICE:/PATH
        refused(
            &resolve("copy", &[&src, &tr.p("home")], &[]),
            "not_fat",
            "formatted \"ext4\"",
        );
        refused(
            &resolve("copy", &[&src, "/no/such/place"], &[]),
            "usage",
            "destination must be a path on a mounted FAT/exFAT drive (macOS: \
             /Volumes/MYDRIVE/...,\n       Linux: /media/USER/MYDRIVE/...) or look like \
             DEVICE:/path/on/volume",
        );
        refused(
            &resolve("copy", &[&src], &[]),
            "usage",
            "usage: xfdefrag copy FILE DEVICE:/PATH   or   xfdefrag copy FILE \
             /Volumes/MYDRIVE/PATH\n       (Linux: /media/USER/MYDRIVE/PATH)",
        );
    }

    #[test]
    fn images_are_devices_and_their_paths_are_inside_the_volume() {
        // with the real platform (no fake mounts)
        let tr = Tree::new("img");
        fake_clear();
        let img = tr.p("home/v.img");
        let mut b = vec![0u8; 4096];
        b[510] = 0x55;
        b[511] = 0xAA;
        std::fs::write(&img, &b).expect("image");
        let g = resolve("check", &[&img, "/DIR/f.txt"], &["/g"]);
        let t = ok(&g);
        assert_eq!(t.dev, img);
        assert_eq!(t.files, ["/g", "/DIR/f.txt"]);
        // a macOS BSD name is a device even where no such file exists
        let g = resolve("check", &["rdisk4s1"], &[]);
        assert_eq!(ok(&g).dev, "rdisk4s1");
        // two images
        let img2 = tr.p("home/w.img");
        std::fs::write(&img2, &b).expect("image");
        refused(
            &resolve("check", &[&img, &img2], &[]),
            "usage",
            &format!("more than one device given ({img}, {img2})"),
        );
        // a file that is no image, on a drive that is not FAT (real statfs)
        refused(
            &resolve("check", &[&tr.p("home/src.bin")], &[]),
            "not_fat",
            "is not a FAT/exFAT disk image",
        );
    }
}
