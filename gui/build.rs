// SPDX-License-Identifier: MIT
//! Compiles the window (ui/) and writes the third-party notices that the app
//! shows (src/notices.rs): `$OUT_DIR/third_party.rs`, one `(names, text)` per
//! distinct licence text. The crates come from `cargo tree` (normal
//! dependencies, for the targets of the OS being built), plus what it does not
//! list: Rust's standard library, the fonts, the icons and the shadcn-slint
//! components. A crate that ships no licence file takes the one in
//! licenses/<owner>-<repo>.txt (its repository's), and the build fails if
//! there is none. Only in release builds: in the others the list is empty.
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

fn main() {
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    // Two windows with the same inside: only macOS has a menu bar, and Slint's
    // MenuBar cannot go in an `if` (on Linux it would draw one).
    let ui = if os == "macos" {
        "ui/app-macos.slint"
    } else {
        "ui/app.slint"
    };
    // the tests read what the window says through it
    let debug = env::var("PROFILE").unwrap() == "debug";
    let config = slint_build::CompilerConfiguration::new().with_debug_info(debug);
    slint_build::compile_with_config(ui, config).unwrap();

    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=Cargo.lock");
    println!("cargo::rerun-if-changed=licenses");
    let groups = if debug { Vec::new() } else { notices(&os) };
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("third_party.rs");
    let groups = groups
        .iter()
        .map(|(names, text)| format!("(&{names:?}, {text:?}),\n"));
    fs::write(out, format!("&[{}]", groups.collect::<String>())).unwrap();
}

/// Something inside the app: its name and its licence texts.
type Package = (String, Vec<String>);

fn notices(os: &str) -> Vec<(Vec<String>, String)> {
    let mut packages = crates(os);
    packages.extend(rust_std());
    for (name, file) in [
        ("Atkinson Hyperlegible Next", "fonts/OFL-atkinson-next.txt"),
        ("Atkinson Hyperlegible Mono", "fonts/OFL-atkinson-mono.txt"),
        ("Inter (Slint's fallback font)", "licenses/inter.txt"),
        ("Octicons (mark-github)", "licenses/octicons.txt"),
        ("Lucide", "licenses/lucide.txt"),
        ("shadcn-slint (ui/components)", "licenses/shadcn-slint.txt"),
    ] {
        packages.push((name.into(), vec![read(file)]));
    }

    // one entry per distinct text, with every package that ships it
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

fn read(path: impl AsRef<Path>) -> String {
    let path = path.as_ref();
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("notices: {}: {e}", path.display()));
    String::from_utf8_lossy(&bytes).into_owned()
}

fn run(program: &str, args: &[&str]) -> String {
    let out = Command::new(env::var(program).unwrap()).args(args).output();
    let out = out.unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "notices: {program} {args:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

/// What the app links: normal dependencies only (no build or dev ones), as
/// cargo builds them (the resolve of cargo metadata also lists optional
/// dependencies that no enabled feature turns on).
fn crates(os: &str) -> Vec<Package> {
    let targets = match os {
        "linux" => ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"],
        "macos" => ["x86_64-apple-darwin", "aarch64-apple-darwin"],
        _ => panic!("notices: no targets for {os}"),
    };
    // no colours even with CARGO_TERM_COLOR=always (CI): the output is parsed
    let common = ["--locked", "--color", "never"];
    let tree = ["tree", "-e", "normal", "--prefix", "none", "-f", "{p}"];
    let tree = [&tree[..], &common, &["--target", targets[0]]].concat();
    let tree = run("CARGO", &[&tree[..], &["--target", targets[1]]].concat());
    let meta = [&["metadata", "--format-version", "1"], &common[..]].concat();
    let meta: Value = serde_json::from_str(&run("CARGO", &meta)).unwrap();

    let mut names = BTreeSet::new();
    for line in tree.lines().filter(|l| !l.is_empty()) {
        let mut words = line.split(' ');
        let (name, version) = (words.next().unwrap(), words.next().unwrap());
        let version = version.strip_prefix('v').unwrap();
        // "(proc-macro)", "(*)" (listed before) and the folder of our own
        let from = words.find(|w| !["(proc-macro)", "(*)"].contains(w));
        match from {
            Some(w) if w.starts_with("(/") => continue,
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
            // MPL-2.0 asks to say where the source code is
            let source = if license.contains("MPL") { format!(" ({url})") } else { String::new() };
            (format!("{name} {version}{source}"), files.iter().map(read).collect())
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
    // Slint's crates: all their licences but the two not chosen here
    // (README.md, Licencia)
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

/// The notices of Rust's standard library, which every Rust program carries:
/// the page its toolchain ships (who wrote what), the licence files of each
/// crate in it, and the licences it names without the text.
fn rust_std() -> Vec<Package> {
    let doc = PathBuf::from(run("RUSTC", &["--print", "sysroot"]).trim()).join("share/doc/rust");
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
    let version = run("RUSTC", &["--version"]);
    let version = version.split(' ').nth(1).unwrap();
    crates.insert(0, (format!("Rust standard library {version}"), texts));
    crates
}

/// The text of a page of plain markup (COPYRIGHT-library.html).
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
