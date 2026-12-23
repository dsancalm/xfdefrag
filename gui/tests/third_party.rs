// SPDX-License-Identifier: MIT
//! THIRD-PARTY-NOTICES.md, at the root of the repository, says who wrote what
//! the app carries: it is written from the same data as the app's licences
//! window (third_party.rs), and this fails when a dependency changes and the
//! file does not. To write it again:
//!
//!     UPDATE_NOTICES=1 cargo test --test third_party
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

#[allow(dead_code)] // build.rs uses the rest
#[path = "../third_party.rs"]
mod third_party;
use third_party::{crates, read, Crate, COMPONENTS, LINUX, MACOS, SKIA};

const FILE: &str = "../THIRD-PARTY-NOTICES.md";

/// Inside the AppImage only (appimage-licenses.sh): name, licence, address and
/// file with its text. The app shows the ones of the versions it carries.
const APPIMAGE: [[&str; 4]; 15] = [
    [
        "AppRun",
        "MIT",
        "https://github.com/AppImage/AppImageKit",
        "appimage/AppRun",
    ],
    [
        "type2-runtime",
        "MIT",
        "https://github.com/AppImage/type2-runtime",
        "appimage/type2-runtime",
    ],
    [
        "libfuse (in type2-runtime)",
        "LGPL-2.1-only",
        "https://github.com/libfuse/libfuse",
        "appimage/libfuse",
    ],
    [
        "squashfuse (in type2-runtime)",
        "BSD-2-Clause",
        "https://github.com/vasi/squashfuse",
        "appimage/squashfuse",
    ],
    [
        "mimalloc (in type2-runtime)",
        "MIT",
        "https://github.com/microsoft/mimalloc",
        "appimage/mimalloc",
    ],
    [
        "musl (in type2-runtime)",
        "MIT",
        "https://git.musl-libc.org/cgit/musl",
        "appimage/musl",
    ],
    [
        "zlib (in type2-runtime)",
        "Zlib",
        "https://github.com/madler/zlib",
        "appimage/zlib",
    ],
    [
        "zstd (in type2-runtime)",
        "BSD-3-Clause",
        "https://github.com/facebook/zstd",
        "appimage/zstd",
    ],
    [
        "libxkbcommon.so.0, libxkbcommon-x11.so.0",
        "MIT AND X11 AND MIT-CMU",
        "https://launchpad.net/ubuntu/+source/libxkbcommon",
        "ubuntu/libxkbcommon",
    ],
    [
        "libXcursor.so.1",
        "HPND-sell-variant",
        "https://launchpad.net/ubuntu/+source/libxcursor",
        "ubuntu/libxcursor",
    ],
    [
        "libXi.so.6",
        "MIT-open-group AND SMLNJ AND MIT",
        "https://launchpad.net/ubuntu/+source/libxi",
        "ubuntu/libxi",
    ],
    [
        "libxcb-xkb.so.1",
        "X11",
        "https://launchpad.net/ubuntu/+source/libxcb",
        "ubuntu/libxcb",
    ],
    [
        "libXext.so.6",
        "MIT-open-group AND X11 AND HPND AND HPND-sell-variant AND SMLNJ AND MIT AND ISC AND HPND-doc AND HPND-doc-sell",
        "https://launchpad.net/ubuntu/+source/libxext",
        "ubuntu/libxext",
    ],
    [
        "libXfixes.so.3",
        "MIT AND HPND-sell-variant",
        "https://launchpad.net/ubuntu/+source/libxfixes",
        "ubuntu/libxfixes",
    ],
    [
        "libXrender.so.1",
        "HPND-sell-variant",
        "https://launchpad.net/ubuntu/+source/libxrender",
        "ubuntu/libxrender",
    ],
];

/// A line that says whose the work is, not one of the licence's own.
fn is_copyright(line: &str) -> bool {
    let l = line
        .trim_start_matches(|c: char| !c.is_alphanumeric() && c != '©' && c != '(')
        .to_lowercase();
    let year = l.contains(|c: char| c.is_ascii_digit());
    // "(c) You must retain..." is a clause of Apache-2.0
    (l.starts_with("copyright") && (year || l.contains("(c)") || l.contains('©'))
        || (l.starts_with('©') || l.starts_with("(c)")) && year)
        // the FSF signs the text of the LGPL, not the work
        && !["[yyyy]", "{yyyy}", "<year>", "[year]", "free software foundation"]
            .iter()
            .any(|t| l.contains(t))
}

/// The texts, each one once: they differ in who signs them, which goes in the
/// tables, and in their spaces.
#[derive(Default)]
struct Texts {
    index: BTreeMap<String, usize>,
    texts: Vec<String>,
}

impl Texts {
    fn add(&mut self, text: &str) -> usize {
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim_end)
            .filter(|l| !is_copyright(l))
            .collect();
        let key = lines.concat().to_lowercase();
        let key = key.chars().filter(|c| c.is_alphanumeric()).collect();
        *self.index.entry(key).or_insert_with(|| {
            self.texts
                .push(lines.join("\n").trim_matches('\n').to_string());
            self.texts.len()
        })
    }

    /// A row of a table; `authors` for a text without a copyright line.
    fn row(&mut self, first: &str, license: &str, texts: &[String], authors: &str) -> String {
        let mut owners: Vec<String> = Vec::new();
        for line in texts.iter().flat_map(|t| t.lines()) {
            let line = line.trim_matches(|c: char| c.is_whitespace() || "*#/;".contains(c));
            let line = line.trim_end_matches("<br>");
            if is_copyright(line) && !owners.iter().any(|o| o == line) {
                owners.push(line.into());
            }
        }
        if owners.is_empty() {
            owners.push(authors.into());
        }
        let owners = owners.join("\n");
        let owners = owners.replace('&', "&amp;").replace('<', "&lt;");
        let owners = owners.replace('|', "\\|").replace('\n', "<br>");
        let ids: BTreeSet<usize> = texts.iter().map(|t| self.add(t)).collect();
        let ids: Vec<_> = ids.iter().map(|i| format!("[{i}](#texto-{i})")).collect();
        format!("| {first} | {license} | {owners} | {} |\n", ids.join(", "))
    }
}

fn id(c: &Crate) -> String {
    format!("{} {}", c.name, c.version)
}

fn document() -> String {
    let on = |edges, targets: &[&str]| -> BTreeSet<String> {
        crates(edges, targets).iter().map(id).collect()
    };
    let (linux, macos) = (on("normal", &LINUX), on("normal", &MACOS));
    let every = [LINUX, MACOS].concat();
    let linked = crates("normal", &every);
    let building: Vec<String> = crates("normal,build", &every)
        .iter()
        .filter(|c| !linux.contains(&id(c)) && !macos.contains(&id(c)))
        .map(|c| format!("{} ({})", id(c), c.license.replace('/', " OR ")))
        .collect();

    let mut texts = Texts::default();
    let mut out = String::from(
        "# Avisos de terceros

XFDefrag tiene licencia MIT ([LICENSE](LICENSE)). La app que se descarga lleva dentro el trabajo de otras
personas, que está aquí con su licencia, sus avisos de copyright y su dirección. La app enseña estos
mismos avisos, con el texto exacto de cada uno, en **Licencias**.

Este fichero lo escribe `gui/tests/third_party.rs` a partir de `gui/Cargo.lock`: no lo cambies a mano.
Donde una licencia da a elegir (`OR`), XFDefrag usa una de las permisivas; la de Slint, la *Royalty-free
2.0* (ver [README](README.md#licencia)). Los textos iguales salen una sola vez, sin las líneas de copyright,
que están en las tablas.

## Dentro de la app

| Componente | Licencia (SPDX) | Copyright | Texto |
| --- | --- | --- | --- |
",
    );
    for [name, license, url, file] in COMPONENTS {
        let first = format!("[{name}]({url})");
        out += &texts.row(
            &first,
            license,
            &[read(file)],
            &format!("Autores de {name}"),
        );
    }
    out += "| [Biblioteca estándar de Rust](https://github.com/rust-lang/rust) | MIT OR Apache-2.0 | \
            The Rust Project Developers | La de la versión con la que se compila, con los avisos de lo que lleva \
            dentro, está en la app y en `share/doc/rust/COPYRIGHT-library.html` de esa versión |\n";

    out += "\n### Bibliotecas de Rust\n\n| Biblioteca | Sistema | Licencia (SPDX) | Copyright | Texto |\n\
            | --- | --- | --- | --- | --- |\n";
    for c in &linked {
        let id = id(c);
        let system = match (linux.contains(&id), macos.contains(&id)) {
            (true, true) => "Linux, macOS",
            (true, false) => "Linux",
            _ => "macOS",
        };
        let first = format!("[{id}]({}) | {system}", c.url);
        // Cargo takes "/" as OR
        let license = c.license.replace('/', " OR ");
        let authors = match c.authors.join("\n") {
            a if a.is_empty() => format!("Autores de {}", c.name),
            a => a,
        };
        out += &texts.row(&first, &license, &c.texts, &authors);
    }

    out += "\n## Solo en la app de macOS\n\nSkia dibuja la ventana.\n\n\
            | Componente | Licencia (SPDX) | Copyright | Texto |\n| --- | --- | --- | --- |\n";
    for [name, license, url, file] in SKIA {
        let first = format!("[{name}]({url})");
        let authors = format!("Autores de {name}");
        out += &texts.row(&first, license, &[read(file)], &authors);
    }

    out += "\n## Solo en la AppImage de Linux\n\nLas bibliotecas del sistema son las de Ubuntu 22.04, con la \
            versión exacta y la dirección de su código fuente en la app.\n\n\
            | Componente | Licencia (SPDX) | Copyright | Texto |\n| --- | --- | --- | --- |\n";
    for [name, license, url, file] in APPIMAGE {
        let text = read(format!("licenses/{file}.txt"));
        out += &texts.row(
            &format!("[{name}]({url})"),
            license,
            &[text],
            &format!("Autores de {name}"),
        );
    }

    let list = building.join(", ");
    writeln!(
        out,
        "\n## Solo para compilar\n\nNo van dentro de la app: {list}.\n\n## Textos"
    )
    .unwrap();
    for (i, text) in texts.texts.iter().enumerate() {
        writeln!(out, "\n### Texto {}\n\n````text\n{text}\n````", i + 1).unwrap();
    }
    out
}

#[test]
fn the_notices_file_is_up_to_date() {
    let want = document();
    if std::env::var_os("UPDATE_NOTICES").is_some() {
        std::fs::write(FILE, &want).unwrap();
    }
    assert!(
        read(FILE) == want,
        "THIRD-PARTY-NOTICES.md is not up to date: UPDATE_NOTICES=1 cargo test --test third_party"
    );
}

// A library added to the AppImage without its licence here would go unseen.
#[test]
fn every_library_of_the_appimage_is_listed() {
    let script = read("appimage-licenses.sh");
    let libs = script.split("LIBS=(").nth(1).unwrap();
    let libs = libs.split(')').next().unwrap();
    assert!(libs.contains("libXi.so.6"));
    for lib in libs.split_whitespace() {
        let listed = APPIMAGE
            .iter()
            .any(|[name, ..]| name.split(", ").any(|n| n == lib));
        assert!(listed, "{lib} is not in APPIMAGE");
    }
}

// Another version downloads another Skia: look at what its libskia.a carries
// (llvm-ar t) and at the revisions in its DEPS, and update SKIA.
#[test]
fn the_notices_of_skia_are_those_of_the_version_in_use() {
    let used = crates("normal", &MACOS);
    let skia = used.iter().find(|c| c.name == "skia-bindings").unwrap();
    assert_eq!(skia.version, "0.157.0");
}
