// SPDX-License-Identifier: MIT
//! What the app includes from other authors, and its licences. It is used by
//! the app's licences window (build.rs) and by THIRD-PARTY-NOTICES.md
//! (tests/third_party.rs). The crates come from `cargo tree` (normal
//! dependencies), and COMPONENTS lists what it does not show. A crate that
//! ships no licence file uses the one in licenses/<owner>-<repo>.txt (from its
//! repository), and the build fails if there is none.
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

/// Inside the app, in addition to the crates and Rust's standard library: name
/// with its version, licence, address and the file with its text.
pub const COMPONENTS: [[&str; 4]; 6] = [
    [
        "Atkinson Hyperlegible Next 2.001, with tabular figures",
        "OFL-1.1",
        "https://github.com/googlefonts/atkinson-hyperlegible-next",
        "fonts/OFL-atkinson-next.txt",
    ],
    [
        "Atkinson Hyperlegible Mono 2.001",
        "OFL-1.1",
        "https://github.com/googlefonts/atkinson-hyperlegible-next-mono",
        "fonts/OFL-atkinson-mono.txt",
    ],
    [
        "Inter 4.001 (Slint's fallback font)",
        "OFL-1.1",
        "https://github.com/rsms/inter",
        "licenses/inter.txt",
    ],
    [
        "Lucide 1.91.0",
        "ISC AND MIT",
        "https://github.com/lucide-icons/lucide",
        "licenses/lucide.txt",
    ],
    [
        "Octicons 19.33.0 (mark-github)",
        "MIT",
        "https://github.com/primer/octicons",
        "licenses/octicons.txt",
    ],
    [
        "shadcn-slint 3df2fed (ui/components)",
        "MIT-0",
        "https://github.com/dsancalm/shadcn-slint",
        "ui/LICENSE-shadcn-slint",
    ],
];

/// Inside the macOS app: Skia, which skia-bindings downloads already compiled,
/// and what its libskia.a includes, at the revisions of its DEPS file.
pub const SKIA: [[&str; 4]; 7] = [
    [
        "Skia m157",
        "BSD-3-Clause",
        "https://github.com/rust-skia/skia",
        "licenses/skia/skia.txt",
    ],
    [
        "skcms (in Skia)",
        "BSD-3-Clause",
        "https://skia.googlesource.com/skcms",
        "licenses/skia/skcms.txt",
    ],
    [
        "Expat (in Skia)",
        "MIT",
        "https://github.com/libexpat/libexpat",
        "licenses/skia/expat.txt",
    ],
    [
        "libjpeg-turbo (in Skia)",
        "IJG AND BSD-3-Clause AND Zlib",
        "https://github.com/libjpeg-turbo/libjpeg-turbo",
        "licenses/skia/libjpeg-turbo.txt",
    ],
    [
        "libpng (in Skia)",
        "libpng-2.0",
        "https://github.com/pnggroup/libpng",
        "licenses/skia/libpng.txt",
    ],
    [
        "Wuffs (in Skia)",
        "Apache-2.0 OR MIT",
        "https://github.com/google/wuffs",
        "licenses/skia/wuffs.txt",
    ],
    [
        "zlib (in Skia)",
        "Zlib",
        "https://github.com/madler/zlib",
        "licenses/skia/zlib.txt",
    ],
];

/// Inside the app for Windows: what its compiler, MinGW-w64, puts in every
/// program.
pub const MINGW: [[&str; 4]; 3] = [
    [
        "MinGW-w64 runtime",
        "ZPL-2.1 AND ISC AND BSD-2-Clause AND HPND AND SunPro",
        "https://www.mingw-w64.org",
        "licenses/mingw/runtime.txt",
    ],
    [
        "winpthreads (in MinGW-w64)",
        "MIT AND BSD-3-Clause",
        "https://www.mingw-w64.org",
        "licenses/mingw/winpthreads.txt",
    ],
    [
        "libgcc (in GCC, Free Software Foundation)",
        "GPL-3.0-or-later WITH GCC-exception-3.1",
        "https://gcc.gnu.org",
        "licenses/mingw/libgcc.txt",
    ],
];

/// Something inside the app: its name and its licence texts.
type Package = (String, Vec<String>);

/// One entry per distinct licence text in the app, with the names of what uses
/// it and the text.
pub fn notices(os: &str) -> Vec<(Vec<String>, String)> {
    let targets = match os {
        "linux" => &LINUX[..],
        "macos" => &MACOS,
        "windows" => &WINDOWS,
        _ => panic!("notices: no targets for {os}"),
    };
    let named = |c: Crate| (format!("{} {}", c.name, c.version), c.texts);
    let mut packages: Vec<Package> = crates(targets).into_iter().map(named).collect();
    packages.extend(rust_std());
    let only_here = match os {
        "macos" => &SKIA[..],
        "windows" => &MINGW,
        _ => &[],
    };
    for [name, _, _, file] in COMPONENTS.iter().chain(only_here) {
        packages.push((name.to_string(), vec![read(file)]));
    }

    // one entry per distinct text, with every package that uses it
    let mut groups: Vec<(Vec<String>, String)> = Vec::new();
    let mut index = HashMap::new();
    for (name, texts) in packages {
        for text in texts {
            let key: Vec<_> = text.split_whitespace().map(str::to_string).collect();
            let i = *index.entry(key).or_insert_with(|| {
                groups.push((Vec::new(), text.replace("\r\n", "\n").trim().to_string()));
                groups.len() - 1
            });
            if !groups[i].0.contains(&name) {
                groups[i].0.push(name.clone());
            }
        }
    }
    for (names, _) in &mut groups {
        names.sort_by_key(|n| n.to_lowercase());
    }
    groups.sort_by_key(|(names, _)| names[0].to_lowercase());
    groups
}

pub fn read(path: impl AsRef<Path>) -> String {
    let path = path.as_ref();
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("notices: {}: {e}", path.display()));
    String::from_utf8_lossy(&bytes).into_owned()
}

fn run(program: &str, args: &[&str]) -> String {
    let path = env::var(program.to_uppercase()).unwrap_or(program.into());
    let out = Command::new(path).args(args).output();
    let out = out.unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "notices: {program} {args:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

pub const LINUX: [&str; 2] = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"];
pub const MACOS: [&str; 2] = ["x86_64-apple-darwin", "aarch64-apple-darwin"];
pub const WINDOWS: [&str; 1] = ["x86_64-pc-windows-gnu"];

pub struct Crate {
    pub name: String,
    pub version: String,
    pub license: String,
    pub url: String,
    pub authors: Vec<String>,
    pub texts: Vec<String>,
}

/// The crates of other authors that the app links. They come from `cargo tree`,
/// because the resolve of cargo metadata also lists optional dependencies that
/// no enabled feature turns on.
pub fn crates(targets: &[&str]) -> Vec<Crate> {
    // no colours even with CARGO_TERM_COLOR=always (CI), because the output is
    // parsed
    let common = ["--locked", "--color", "never"];
    // procedural macros run while compiling and are not part of the app.
    // Besides, their dependencies are those of the system that compiles
    let edges = "normal,no-proc-macro";
    let tree = ["tree", "-e", edges, "--prefix", "none", "-f", "{p}"];
    // one at a time, because together each target would also get the features
    // of the others
    let trees = targets
        .iter()
        .map(|t| run("cargo", &[&tree[..], &common, &["--target", t]].concat()))
        .collect::<String>();
    let meta = [&["metadata", "--format-version", "1"], &common[..]].concat();
    let meta: Value = serde_json::from_str(&run("cargo", &meta)).unwrap();

    let mut names = BTreeSet::new();
    for line in trees.lines().filter(|l| !l.is_empty()) {
        let mut words = line.split(' ');
        let (name, version) = (words.next().unwrap(), words.next().unwrap());
        let version = version.strip_prefix('v').unwrap();
        // "(*)" (already listed) and the folder of our own crates
        let from = words.find(|w| *w != "(*)");
        match from {
            Some(w) if Path::new(&w[1..]).is_absolute() => continue,
            Some(_) => panic!("notices: crate from an unexpected source: {line}"),
            None => names.insert((name, version)),
        };
    }
    let packages = meta["packages"].as_array().unwrap();
    names
        .into_iter()
        .map(|(name, version)| {
            let p = packages
                .iter()
                .find(|p| p["name"] == name && p["version"] == version)
                .unwrap_or_else(|| panic!("notices: {name} {version} is not in cargo metadata"));
            let license = p["license"].as_str().unwrap_or("?");
            let url = p["repository"].as_str().unwrap_or("");
            let dir = Path::new(p["manifest_path"].as_str().unwrap()).parent();
            let mut files = license_files(dir.unwrap());
            if files.is_empty() {
                files.push(vendored(url).unwrap_or_else(|| {
                    panic!("notices: {name} ({license}, {url}) ships no licence file: add its text to gui/licenses/")
                }));
            }
            let authors = p["authors"].as_array().unwrap().iter();
            Crate {
                name: name.into(),
                version: version.into(),
                license: license.into(),
                url: url.into(),
                authors: authors.map(|a| a.as_str().unwrap().into()).collect(),
                texts: files.iter().map(read).collect(),
            }
        })
        .collect()
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten();
    let mut files: Vec<_> = entries.map(|e| e.unwrap().path()).collect();
    files.retain(|p| p.is_file());
    files.sort();
    files
}

fn name(p: &Path) -> String {
    p.file_name().unwrap().to_string_lossy().to_lowercase()
}

fn license_files(dir: &Path) -> Vec<PathBuf> {
    const LICENSE_FILE: [&str; 6] = [
        "license",
        "licence",
        "copying",
        "notice",
        "unlicense",
        "copyright",
    ];
    let mut found = files(dir);
    found.retain(|p| LICENSE_FILE.iter().any(|l| name(p).starts_with(l)));
    // Slint's crates include all their licences except the two not chosen here
    // (README.md, License)
    found.extend(files(&dir.join("LICENSES")).into_iter().filter(|p| {
        !name(p).starts_with("gpl-3.0") && !name(p).starts_with("licenseref-slint-software")
    }));
    found
}

/// licenses/<owner>-<repo>.txt for a crate that ships no licence file.
fn vendored(url: &str) -> Option<PathBuf> {
    let mut path = url.split_once("github.com/")?.1.split('/');
    let (owner, repo) = (path.next()?, path.next()?.trim_end_matches(".git"));
    let file = Path::new("licenses").join(format!("{owner}-{repo}.txt"));
    file.exists().then_some(file)
}

/// The notices of Rust's standard library, which every Rust program includes.
/// They are the page its toolchain ships (with the authors), the licence files
/// of each crate in it, and the licences it names without the text.
fn rust_std() -> Vec<Package> {
    let doc = PathBuf::from(run("rustc", &["--print", "sysroot"]).trim()).join("share/doc/rust");
    let page = doc.join("COPYRIGHT-library.html");
    assert!(
        page.exists(),
        "notices: {} not found: build with a Rust toolchain from rustup",
        page.display()
    );
    let page = read(page);
    let page = page.split_once("</head>").unwrap().1;
    let (mut taken, mut crates) = (0, Vec::new());
    for section in page.split("<h3>").skip(1) {
        let (name, body) = section.split_once("</h3>").unwrap();
        let name = html_text(name);
        let name = name.trim_start_matches(|c: char| !c.is_alphanumeric());
        let texts: Vec<_> = body
            .split("<pre>")
            .skip(1)
            .map(|t| html_text(t.split_once("</pre>").unwrap().0))
            .collect();
        taken += texts.len();
        if !texts.is_empty() {
            crates.push((format!("{} (Rust standard library)", name.trim()), texts));
        }
    }
    let mut parts = page.split("<details>");
    let mut own = parts.next().unwrap().to_string();
    let mut details = 0;
    for part in parts {
        details += 1;
        own += part.split_once("</details>").unwrap().1;
    }
    assert!(
        taken > 0 && taken == details,
        "notices: COPYRIGHT-library.html has another format"
    );
    let mut texts = vec![html_text(&own)];
    for l in ["MIT", "Apache-2.0", "BSD-2-Clause", "Unicode-3.0"] {
        texts.push(read(doc.join(format!("licenses/{l}.txt"))));
    }
    let version = run("rustc", &["--version"]);
    let version = version.split(' ').nth(1).unwrap();
    crates.insert(0, (format!("Rust standard library {version}"), texts));
    crates
}

/// The text of a page with simple markup (COPYRIGHT-library.html).
fn html_text(html: &str) -> String {
    let mut text = String::new();
    for (i, part) in html.split('<').enumerate() {
        text += if i == 0 {
            part
        } else {
            part.split_once('>').unwrap().1
        };
    }
    for (entity, c) in [
        ("&#34;", "\""),
        ("&#39;", "'"),
        ("&#60;", "<"),
        ("&#62;", ">"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&amp;", "&"),
    ] {
        text = text.replace(entity, c);
    }
    let mut lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    lines.dedup_by(|a, b| a.is_empty() && b.is_empty());
    lines.join("\n")
}
