// SPDX-License-Identifier: MIT
//! The licences of the system libraries inside the AppImage, for the licences
//! window. They are read from usr/share/doc and usr/share/common-licenses of
//! the AppImage (gui/appimage-licenses.sh). What is compiled into the app
//! itself is in THIRD_PARTY (build.rs).

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// What is compiled into the app (build.rs). Empty in debug builds.
pub static THIRD_PARTY: &[(&[&str], &str)] = include!(concat!(env!("OUT_DIR"), "/third_party.rs"));

#[derive(Debug, PartialEq)]
pub struct Group {
    pub names: Vec<String>,
    pub text: String,
}

/// usr/share of the AppImage this app runs from, or None outside an AppImage.
/// APPDIR is not enough to know it, because an app started from another
/// AppImage inherits that variable.
fn share(appdir: Option<OsString>) -> Option<PathBuf> {
    let dir = PathBuf::from(appdir?).canonicalize().ok()?;
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    exe.starts_with(&dir).then(|| dir.join("usr/share"))
}

/// One group per distinct text. The packages go first, each with the name,
/// version and address of its source code (doc/sources.txt), followed by the
/// full texts of the licences they refer to.
fn read(share: &Path) -> Vec<Group> {
    let doc = share.join("doc");
    let list = std::fs::read_to_string(doc.join("sources.txt")).unwrap_or_default();
    let sources: HashMap<&str, &str> = list.lines().filter_map(|l| l.split_once(' ')).collect();
    let mut packages = texts(&doc, "copyright", |n| {
        sources.get(n).unwrap_or(&n).to_string()
    });
    packages.extend(texts(&share.join("common-licenses"), "", str::to_string));
    packages
}

/// The texts in `dir`/<entry>/`file`. If `file` is empty, the entries
/// themselves are the texts.
fn texts(dir: &Path, file: &str, name: impl Fn(&str) -> String) -> Vec<Group> {
    let mut by_text: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = if file.is_empty() {
            e.path()
        } else {
            e.path().join(file)
        };
        // a byte that is not UTF-8 must not hide a licence
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let names = by_text
            .entry(String::from_utf8_lossy(&bytes).trim().to_string())
            .or_default();
        let name = name(&e.file_name().to_string_lossy());
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let mut groups: Vec<Group> = by_text
        .into_iter()
        .map(|(text, mut names)| {
            names.sort();
            Group { names, text }
        })
        .collect();
    groups.sort_by(|a, b| a.names.cmp(&b.names));
    groups
}

pub fn system() -> Vec<Group> {
    share(std::env::var_os("APPDIR"))
        .map(|s| read(&s))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    // LGPL and GPL require the notice, the full licence and the way to get the
    // source code, so each package must keep the three.
    #[test]
    fn every_package_keeps_its_notice_and_source() {
        let share = std::env::temp_dir().join(format!("xfdefrag-notices-{}", std::process::id()));
        let put = |path: &str, text: &[u8]| {
            let p = share.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        put(
            "doc/sources.txt",
            b"libcairo2 cairo 1.16.0-5 (https://x/cairo)\n\
              libcairo-gobject2 cairo 1.16.0-5 (https://x/cairo)\n\
              libzstd1 libzstd 1.4.8 (https://x/libzstd)\n",
        );
        put("doc/libcairo2/copyright", b"Cairo, LGPL-2.1\n");
        put("doc/libcairo-gobject2/copyright", b"Cairo, LGPL-2.1\n");
        put("doc/libzstd1/copyright", b"Zstd \xa9 Meta\n");
        put("doc/musl/copyright", b"musl, MIT\n");
        put("common-licenses/LGPL-2.1", b"GNU LESSER\n");
        let got: Vec<(String, String)> = read(&share)
            .into_iter()
            .map(|g| (g.names.join("|"), g.text))
            .collect();
        std::fs::remove_dir_all(&share).unwrap();
        let want = [
            ("cairo 1.16.0-5 (https://x/cairo)", "Cairo, LGPL-2.1"),
            ("libzstd 1.4.8 (https://x/libzstd)", "Zstd \u{fffd} Meta"),
            ("musl", "musl, MIT"),
            ("LGPL-2.1", "GNU LESSER"),
        ];
        assert_eq!(got, want.map(|(n, t)| (n.to_string(), t.to_string())));
    }

    // An APPDIR inherited from another AppImage would show the licences of that
    // one.
    #[test]
    fn only_the_appimage_that_holds_this_program() {
        let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        let own = exe.parent().unwrap();
        assert_eq!(share(Some(own.into())), Some(own.join("usr/share")));
        let other = own.join("another.AppDir");
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(share(Some(other.clone().into())), None);
        std::fs::remove_dir(other).unwrap();
        assert_eq!(share(None), None);
    }
}
