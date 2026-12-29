// SPDX-License-Identifier: MIT
//! THIRD-PARTY-NOTICES.md, at the root of the repository, lists the authors of
//! everything the app includes. It is generated from the same data as the app's
//! licences window (third_party.rs), and this test fails when a dependency
//! changes and the file does not. To generate it again:
//!
//!     UPDATE_NOTICES=1 cargo test --test third_party
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

#[allow(dead_code)] // build.rs uses the rest
#[path = "../third_party.rs"]
mod third_party;
use third_party::{crates, read, Crate, COMPONENTS, LINUX, MACOS, MINGW, SKIA, WINDOWS};

const FILE: &str = "../THIRD-PARTY-NOTICES.md";

/// Only inside the AppImage (appimage-licenses.sh): name, licence, address and
/// the file with its text. The app shows those of the versions it includes.
const APPIMAGE: [[&str; 4]; 15] = [
    [
        "AppRun",
        "MIT",
        "https://github.com/AppImage/AppImageKit",
        "appimage/AppRun",
    ],
    [
        "type2-runtime fedfad5",
        "MIT",
        "https://github.com/AppImage/type2-runtime",
        "appimage/type2-runtime",
    ],
    [
        "libfuse 3.15.0 (in type2-runtime)",
        "LGPL-2.1-only",
        "https://github.com/libfuse/libfuse",
        "appimage/libfuse",
    ],
    [
        "squashfuse 0.5.2 (in type2-runtime)",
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

/// On the website (web/), in addition to what it shares with the app.
const WEB: [[&str; 4]; 4] = [
    [
        "Manrope 4.505",
        "OFL-1.1",
        "https://github.com/googlefonts/manrope",
        "../web/fonts/OFL-manrope.txt",
    ],
    [
        "Atkinson Hyperlegible Next y Mono 2.001",
        "OFL-1.1",
        "https://github.com/googlefonts/atkinson-hyperlegible-next",
        "../web/fonts/OFL-atkinson-next.txt",
    ],
    [
        "Lucide",
        "ISC AND MIT",
        "https://github.com/lucide-icons/lucide",
        "../web/img/LICENSE-lucide.txt",
    ],
    [
        "Octicons",
        "MIT",
        "https://github.com/primer/octicons",
        "../web/img/LICENSE-octicons.txt",
    ],
];

const SLINT: &str = "
## Slint: qué licencia se usa

Slint se ofrece con tres licencias a elegir. XFDefrag usa la **Slint Royalty-free Desktop, Mobile, and
Web Applications License, versión 2.0** (`LicenseRef-Slint-Royalty-free-2.0`, con su texto más abajo), no la
GPL-3.0 ni la comercial.

- **Permiso** (apartado 1): se puede distribuir Slint sin pagar como parte de una aplicación de escritorio, como
  XFDefrag. La licencia no exige nada sobre la del resto de la aplicación, así que el código de XFDefrag
  sigue siendo MIT. Slint, dentro de la descarga, no lo es.
- **Atribución** (apartado 2, opción b): se debe mostrar la insignia #MadeWithSlint en una página pública, junto a las
  descargas. Está en la [web](https://xfdefrag.app/) y en el [README](README.es.md#instalación).
- **Límites** (apartado 3): no se puede distribuir Slint por separado, usarlo en sistemas embebidos ni distribuir
  una aplicación que exponga sus API, y es necesario conservar sus avisos. Quien reutilice el código de
  XFDefrag con Slint también debe cumplirlos.
";

const GCC: &str = "
De libgcc se usa solo lo que GCC añade a cualquier programa que compila. Su licencia es la GPL-3.0 con la *GCC Runtime
Library Exception*, que permite distribuir el programa con la licencia que se quiera, por lo que el código de XFDefrag
sigue siendo MIT. Las demás bibliotecas que usa la aplicación son parte de Windows y no se distribuyen con ella.
";

const LGPL: &str = "
### libfuse, con licencia LGPL-2.1

Es el único componente con *copyleft*. No está enlazado con XFDefrag, sino que se incluye en type2-runtime, el
programa que abre la AppImage, que es un ejecutable aparte. A continuación se indica qué exige la LGPL y dónde se
cumple:

- **Aviso y licencia**: el copyright está en la tabla y el texto completo, más abajo y en **Licencias**.
- **Código fuente**: [libfuse 3.15.0](https://github.com/libfuse/libfuse/releases/tag/fuse-3.15.0) con
  [un parche](https://github.com/AppImage/type2-runtime/blob/fedfad5/patches/libfuse/mount.c.diff) de type2-runtime.
- **Posibilidad de cambiarla**: type2-runtime es libre (MIT) y su código incluye [los pasos para
  compilarlo](https://github.com/AppImage/type2-runtime/tree/fedfad5) con otra libfuse. La AppImage se abre
  con `--appimage-extract` y se vuelve a montar con `appimagetool --runtime-file`.

Con `./xfdefrag-gui-linux-x86_64.AppImage --appimage-version` se muestra la versión de type2-runtime de una
descarga.
";

/// Whether a line credits the authors, rather than being part of the licence
/// itself.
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

/// The licence texts, each one once. Copies of the same text differ only in the
/// authors, who go in the tables, and in the spaces.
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
    let on = |targets: &[&str]| -> BTreeSet<String> { crates(targets).iter().map(id).collect() };
    let systems = [
        ("Linux", on(&LINUX)),
        ("macOS", on(&MACOS)),
        ("Windows", on(&WINDOWS)),
    ];
    let every = [&LINUX[..], &MACOS, &WINDOWS].concat();
    let linked = crates(&every);

    let mut texts = Texts::default();
    let mut out = String::from(
        "# Avisos de terceros

XFDefrag tiene licencia MIT ([LICENSE](LICENSE)). La aplicación que se descarga incluye el trabajo de otras
personas. En este documento se indican su licencia, sus avisos de copyright y su dirección. La aplicación muestra
estos mismos avisos, con el texto exacto de cada uno, en **Licencias**.

Este fichero se genera con `gui/tests/third_party.rs` a partir de `gui/Cargo.lock` y no se debe cambiar a mano.
Cuando una licencia permite elegir (`OR`), XFDefrag usa una de las permisivas. De las de Slint se usa la
*Royalty-free 2.0* ([más abajo](#slint-qué-licencia-se-usa)). Los textos iguales aparecen una sola vez, sin las
líneas de copyright, que están en las tablas.

## Dentro de la aplicación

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
            The Rust Project Developers | La de la versión con la que se compila, con los avisos de lo que \
            incluye, está en la aplicación y en `share/doc/rust/COPYRIGHT-library.html` de esa versión |\n";

    out += "\n### Bibliotecas de Rust\n\n| Biblioteca | Sistema | Licencia (SPDX) | Copyright | Texto |\n\
            | --- | --- | --- | --- | --- |\n";
    for c in &linked {
        let id = id(c);
        let on = systems.iter().filter(|(_, all)| all.contains(&id));
        let system = on.map(|(name, _)| *name).collect::<Vec<_>>().join(", ");
        let first = format!("[{id}]({}) | {system}", c.url);
        // Cargo takes "/" as OR
        let license = c.license.replace('/', " OR ");
        let authors = match c.authors.join("\n") {
            a if a.is_empty() => format!("Autores de {}", c.name),
            a => a,
        };
        out += &texts.row(&first, &license, &c.texts, &authors);
    }

    for (intro, components) in [
        (
            "macOS\n\nLa ventana se dibuja con Skia.",
            &SKIA[..],
        ),
        (
            "Windows\n\nEl compilador, MinGW-w64, enlaza dentro su propia biblioteca de C, para que no haya que instalar nada antes.",
            &MINGW,
        ),
    ] {
        out += &format!(
            "\n## Solo en la aplicación de {intro}\n\n\
             | Componente | Licencia (SPDX) | Copyright | Texto |\n| --- | --- | --- | --- |\n"
        );
        for [name, license, url, file] in components {
            let first = format!("[{name}]({url})");
            let authors = format!("Autores de {name}");
            out += &texts.row(&first, license, &[read(file)], &authors);
        }
    }

    out += GCC;

    out += "\n## Solo en la AppImage de Linux\n\nLas bibliotecas del sistema son las de Ubuntu 22.04, con la \
            versión exacta y la dirección de su código fuente en la aplicación.\n\n\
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

    out += LGPL;

    out += "
## Solo en la web

| Componente | Licencia (SPDX) | Copyright | Texto |
| --- | --- | --- | --- |
";
    for [name, license, url, file] in WEB {
        let first = format!("[{name}]({url})");
        let authors = format!("Autores de {name}");
        out += &texts.row(&first, license, &[read(file)], &authors);
    }
    out += "| [Insignia #MadeWithSlint](https://github.com/slint-ui/slint/tree/v1.19.1/logo), también en el README, sin \
            cambios | CC-BY-ND-4.0 | Copyright © SixtyFPS GmbH &lt;info@slint.dev> | \
            [En creativecommons.org](https://creativecommons.org/licenses/by-nd/4.0/legalcode) |

## Solo en el repositorio

| Componente | Licencia (SPDX) | Copyright | Texto |
| --- | --- | --- | --- |
| [Contributor Covenant 2.1](https://www.contributor-covenant.org/es/version/2/1/code_of_conduct/), en \
            `.github/CODE_OF_CONDUCT.md`, con el modo de contacto añadido | CC-BY-4.0 | Autores de Contributor Covenant | \
            [En creativecommons.org](https://creativecommons.org/licenses/by/4.0/legalcode) |
";
    out += SLINT;
    out += "
## Textos
";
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
    let have = read(FILE);
    if have != want {
        let both = have.lines().zip(want.lines());
        let i = both.take_while(|(a, b)| a == b).count();
        panic!(
            "THIRD-PARTY-NOTICES.md is not up to date: UPDATE_NOTICES=1 cargo test --test third_party\n\
             first difference, line {}:\n  in the file: {:?}\n  should be:   {:?}",
            i + 1,
            have.lines().nth(i),
            want.lines().nth(i),
        );
    }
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
    let used = crates(&MACOS);
    let skia = used.iter().find(|c| c.name == "skia-bindings").unwrap();
    assert_eq!(skia.version, "0.157.0");
}
