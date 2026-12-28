// SPDX-License-Identifier: MIT
//! The app's texts in Spanish (Spain and Latin America) and English, and how
//! each language writes numbers, sizes and times. It uses its own tables
//! instead of a library. The texts are in Spanish for any es-* and in English
//! otherwise (`set_lang`).

use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Lang {
    Es,
    En,
}

thread_local! {
    /// It belongs to the window's thread, the only one that shows anything.
    static LANG: Cell<Lang> = const { Cell::new(Lang::Es) };
}

pub fn set_lang(l: Lang) {
    LANG.set(l);
}

/// A text by its key, or the key itself if there is no such text.
pub fn t(key: &str) -> &str {
    let here = if cfg!(windows) { WINDOWS } else { &[] };
    match here.iter().chain(TEXTS).find(|(k, ..)| *k == key) {
        Some((_, es, en)) => match LANG.get() {
            Lang::Es => es,
            Lang::En => en,
        },
        None => key,
    }
}

/// `t` with its variables: tv("copy.in", &[("a", bytes(3e6)), ("b", dir)]).
pub fn tv(key: &str, vars: &[(&str, String)]) -> String {
    let mut out = String::new();
    let mut rest = t(key);
    while let Some((before, after)) = rest.split_once('{') {
        let (name, after) = after.split_once('}').unwrap_or((after, ""));
        out += before;
        out += vars.iter().find(|(k, _)| *k == name).map_or("", |v| &v.1);
        rest = after;
    }
    out + rest
}

/// Singular/plural pick: tn(3, "facts.files1", "facts.files").
pub fn tn(n: u64, one: &str, many: &str) -> String {
    tv(if n == 1 { one } else { many }, &[("n", num(n as f64))])
}

/// `n` with between `min` and `max` decimals, as Intl.NumberFormat wrote it. It
/// rounds the shortest decimal equal to `n`, with halves away from zero.
fn decimal(n: f64, min: usize, max: usize) -> String {
    let s = format!("{}", n.abs());
    let (whole, frac) = s.split_once('.').unwrap_or((&s, ""));
    let mut digits: Vec<u8> = whole.bytes().chain(frac.bytes()).collect();
    let point = whole.len();
    let up = digits.get(point + max).is_some_and(|d| *d >= b'5');
    digits.resize(point + max, b'0');
    if up {
        match digits.iter().rposition(|d| *d != b'9') {
            Some(i) => {
                digits[i] += 1;
                digits[i + 1..].fill(b'0');
            }
            None => {
                digits.fill(b'0');
                digits.insert(0, b'1');
            }
        }
    }
    // INFALLIBLE: made of the ASCII that format! wrote for a number
    let digits = String::from_utf8(digits).unwrap();
    let (whole, mut frac) = digits.split_at(digits.len() - max);
    while frac.len() > min && frac.ends_with('0') {
        frac = &frac[..frac.len() - 1];
    }
    // Spanish does not separate four figures: 1234, but 12.345
    let (group, point, together) = match LANG.get() {
        Lang::Es => ('.', ',', 4),
        Lang::En => (',', '.', 3),
    };
    let mut out = String::new();
    if n < 0.0 {
        out.push('-');
    }
    for (i, d) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 && whole.len() > together {
            out.push(group);
        }
        out.push(d);
    }
    if !frac.is_empty() {
        out.push(point);
        out += frac;
    }
    out
}

/// A whole number: 12.345 in Spanish, 12,345 in English.
pub fn num(n: f64) -> String {
    decimal(n, 0, 0)
}

const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];

/// Sizes in decimal units (1 GB = 1000³ bytes): 64,0 GB · 820 MB.
pub fn bytes(b: f64) -> String {
    let mut u = 0;
    let mut v = b;
    while v >= 999.95 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    let digits = (u > 0 && v < 99.95) as usize;
    format!("{} {}", decimal(v, digits, digits), UNITS[u])
}

/// Cluster and cell sizes are powers of two. They are shown as in the format
/// dialogs people know (4 KB, 128 KB, 32 MB), in binary units.
pub fn block_size(b: f64) -> String {
    let mut u = 0;
    let mut v = b;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    let digits = (v.fract() != 0.0) as usize;
    format!("{} {}", decimal(v, digits, digits), UNITS[u])
}

/// Elapsed time: 3:08, or 1:02:03 after one hour.
pub fn duration(sec: f64) -> String {
    let s = sec.max(0.0) as u64;
    let (h, m, s) = (s / 3600, s % 3600 / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A time that is only an estimate: 35 s, 12 min or 1 h 20 min.
pub fn roughly(sec: f64) -> String {
    let s = (sec / 5.0).ceil().max(1.0) as u64 * 5;
    if s < 60 {
        return format!("{s} s");
    }
    let mut min = (sec / 60.0).round() as u64;
    if min >= 60 {
        min = (sec / 300.0).round() as u64 * 5;
    }
    match (min / 60, min % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{} h", num(h as f64)),
        (h, m) => format!("{} h {m} min", num(h as f64)),
    }
}

/// An estimate shown as a countdown: 45 s, 2 min 5 s or 1 h 20 min 5 s.
pub fn countdown(sec: f64) -> String {
    let s = sec.ceil().max(1.0) as u64;
    match (s / 3600, s % 3600 / 60, s % 60) {
        (0, 0, s) => format!("{s} s"),
        (0, m, s) => format!("{m} min {s} s"),
        (h, m, s) => format!("{h} h {m} min {s} s"),
    }
}

/// A fraction as a percentage: 12,5 % in Spanish (with a non-breaking space),
/// 12.5% in English.
pub fn percent(p: f64) -> String {
    percent_with(p, 0)
}

/// The percentage of the work in progress. It always has a decimal below 10 %,
/// so that its width does not change between 1,9 % and 2 %.
pub fn running_percent(p: f64) -> String {
    percent_with(p, (p > 0.0 && p < 0.1) as usize)
}

fn percent_with(p: f64, digits: usize) -> String {
    // the point is moved instead of multiplying, because 0.07 * 100 is
    // 7.000000000000001
    // INFALLIBLE: a fraction of a total that is not 0, so it is a finite number
    let hundred: f64 = format!("{p}e2").parse().unwrap();
    let space = match LANG.get() {
        Lang::Es => "\u{a0}",
        Lang::En => "",
    };
    format!("{}{space}%", decimal(hundred, digits, 1))
}

/// Key, Spanish, English. {n}, {a}… are replaced when used (`tv`).
#[rustfmt::skip]
const TEXTS: &[(&str, &str, &str)] = &[
    // Screen 1: drives
    ("drives.title", "Elige una unidad", "Choose a drive"),
    ("drives.lead", "Pendrives, tarjetas SD y discos externos con FAT32, exFAT o NTFS.", "USB sticks, SD cards and external disks with FAT32, exFAT or NTFS."),
    ("drives.scanning", "Escaneando…", "Scanning…"),
    ("drives.noName", "Sin nombre", "No name"),
    ("drives.mountedAt", "montada en {a}", "mounted at {a}"),
    ("drives.notMounted", "sin montar", "not mounted"),
    ("drives.oldFat", "solo formatear", "format only"),
    ("drives.openImage", "Abrir una imagen de disco…", "Open a disk image…"),
    ("drives.showAll", "Incluir discos no extraíbles", "Also show non-removable disks"),
    ("drives.password", "Al elegir una unidad, el sistema te pedirá permiso una vez para usarla.", "When you choose a drive, the system will ask once for permission to use it."),
    ("drives.plugged", "Conectada: {a}", "Plugged in: {a}"),
    ("drives.unplugged", "Desconectada: {a}", "Unplugged: {a}"),
    ("drives.empty.title", "No hay ninguna unidad FAT, exFAT o NTFS conectada", "No FAT, exFAT or NTFS drive is connected"),
    ("drives.empty.body", "Conecta un pendrive, una tarjeta SD o un disco externo y aparecerá aquí en unos segundos. Si ya está conectado y no aparece, tiene otro formato (APFS, ext4…). Si es un disco interno, activa «Incluir discos no extraíbles».", "Connect a USB stick, an SD card or an external disk and it will show up here in a few seconds. If it’s connected and isn’t listed, it has another format (APFS, ext4…). For an internal disk, turn on “Also show non-removable disks”."),
    ("drives.noUdisks.title", "No se pueden buscar unidades", "Can’t look for drives"),
    ("drives.noUdisks.body", "No responde udisks2, el servicio con el que la app encuentra las unidades y pide permiso para abrirlas. Instala el paquete udisks2 si no lo tienes o reinicia el servicio si ya lo tienes. También puedes abrir una imagen de disco.", "udisks2, the service the app uses to find drives and ask for permission to open them, isn’t answering. Install the udisks2 package if you don’t have it, or restart the service if you do. You can also open a disk image."),
    ("drives.github", "Ver el código en GitHub", "View the source on GitHub"),
    ("licenses.open", "Licencias", "Licenses"),
    ("licenses.title", "Licencias de terceros", "Third-party licenses"),
    ("licenses.body", "XFDefrag lleva dentro estos programas, fuentes e iconos de código abierto. Estos son sus avisos de copyright y sus licencias.", "XFDefrag includes these open source programs, fonts and icons. Here are their copyright notices and licenses."),
    ("licenses.loading", "Cargando…", "Loading…"),
    ("licenses.dev", "La lista se crea al compilar la app.", "The list is made when the app is built."),
    ("licenses.system", "Bibliotecas del sistema", "System libraries"),
    ("licenses.systemBody", "Acompañan a la app dentro del AppImage; casi todas son de Ubuntu. Junto a cada una está la dirección de su código fuente. Los textos completos de las licencias están al final.", "They ship with the app inside the AppImage, and most come from Ubuntu. The address of its source code is next to each one. The full license texts are at the end."),
    ("licenses.close", "Cerrar", "Close"),
    ("drives.loading", "Buscando unidades…", "Looking for drives…"),
    ("drives.notMountedAgain", "No se pudo volver a montar {a}", "Couldn’t mount {a} again"),
    ("drives.error", "No se pudo leer la lista de unidades", "Couldn’t read the list of drives"),
    ("about.title", "Qué hace XFDefrag", "What XFDefrag does"),
    ("about.p1", "Junta en una sola pieza los archivos troceados de las unidades FAT32, exFAT y NTFS. Sirve sobre todo para archivos grandes que tienen que estar en una pieza, como imágenes .iso o .img y discos virtuales.", "It puts each fragmented file on FAT32, exFAT and NTFS drives back into one piece. This matters most for large files that have to be in one piece, such as .iso or .img images and virtual disks."),
    ("about.before", "Antes: archivos en piezas", "Before: files in pieces"),
    ("about.after", "Después: cada archivo en un bloque", "After: each file in one block"),
    ("about.p2", "XFDefrag apunta cada movimiento en un diario antes de hacerlo. Si se va la luz o desconectas la unidad a mitad del trabajo, los archivos quedan enteros y la unidad se puede reparar después.", "XFDefrag writes every move to a journal before making it. If the power goes out or you unplug the drive halfway through, your files stay intact and the drive can be repaired afterwards."),
    ("about.backup", "Haz una copia de seguridad antes.", "Make a backup first."),
    ("about.backupRest", "XFDefrag nunca deja un archivo a medio mover, pero los discos fallan.", "XFDefrag never leaves a file partly moved, but drives do fail."),
    // Top bar
    ("top.drives", "Unidades", "Drives"),
    ("top.analysis", "Análisis", "Analysis"),
    ("top.result", "Resultado", "Result"),
    ("top.reanalyze", "Analizar otra vez", "Analyze again"),
    // Map
    ("map.title", "Mapa de la unidad", "Drive map"),
    ("map.cell", "Cada celda: {a}", "Each cell: {a}"),
    ("map.aria", "Mapa de clústeres de la unidad: {a}", "Cluster map of the drive: {a}"),
    ("map.noData", "No hay mapa de esta unidad", "There’s no map of this drive"),
    ("map.reading", "Leyendo la unidad…", "Reading the drive…"),
    ("cls.0", "Libre", "Free"),
    ("cls.1", "En uso", "In use"),
    ("cls.2", "En piezas", "In pieces"),
    ("cls.3", "Del sistema", "System"),
    ("cls.3long", "Del sistema (no se mueve)", "System (not moved)"),
    ("cls.4", "Leyendo", "Reading"),
    ("cls.5", "Escribiendo", "Writing"),
    ("cls.t", "Aquí irá el archivo", "The file will go here"),
    ("cls.tn", "Aquí irán los archivos", "The files will go here"),
    ("cls.g", "Huecos donde cabe", "Gaps it fits in"),
    // Facts of the volume
    ("facts.capacity", "Capacidad", "Capacity"),
    ("facts.clusters", "en clústeres de {a}", "in {a} clusters"),
    ("facts.used", "Ocupado", "Used"),
    ("facts.content", "Contenido", "Contents"),
    ("facts.files", "{n} archivos", "{n} files"),
    ("facts.files1", "1 archivo", "1 file"),
    ("facts.folders", "{n} carpetas", "{n} folders"),
    ("facts.folders1", "1 carpeta", "1 folder"),
    ("facts.free", "Espacio libre", "Free space"),
    ("facts.holes", "{n} huecos; el mayor, {a}", "{n} gaps; the largest, {a}"),
    ("facts.oneHole", "en un solo hueco", "in a single gap"),
    ("facts.noHole", "sin espacio libre", "no free space"),
    // Screen 2: analysis
    ("analysis.reading", "Leyendo la unidad", "Reading the drive"),
    ("analysis.readingLead", "Puede tardar un poco en unidades grandes.", "This can take a while on large drives."),
    ("analysis.asking", "Abriendo la unidad", "Opening the drive"),
    ("analysis.askingLead", "El sistema desmonta la unidad y te pide permiso para usarla.", "The system unmounts the drive and asks for your permission to use it."),
    ("analysis.cancel", "Cancelar", "Cancel"),
    ("analysis.cancelling", "Cancelando…", "Cancelling…"),
    ("analysis.title", "{n} archivos en piezas", "{n} files in pieces"),
    ("analysis.title1", "1 archivo en piezas", "1 file in pieces"),
    ("analysis.title0", "Ningún archivo en piezas", "No files in pieces"),
    ("analysis.lead", "En total, {a} repartidos en {n} piezas.", "{a} in all, split into {n} pieces."),
    ("analysis.titleEmpty", "La unidad está vacía", "The drive is empty"),
    ("analysis.leadEmpty", "No hay archivos que desfragmentar.", "There are no files to defragment."),
    ("analysis.lead0", "Cada archivo está en un solo bloque.", "Every file is in a single block."),
    ("analysis.folders", "Hay {n} carpetas en piezas.", "{n} folders are in pieces."),
    ("analysis.folders1", "Hay 1 carpeta en piezas.", "1 folder is in pieces."),
    ("analysis.solidTitle", "Esta unidad no tiene piezas móviles", "This drive has no moving parts"),
    ("analysis.solidBody", "Es un SSD, un NVMe o una tarjeta SD, así que la fragmentación no la hace más lenta. Desfragmentarla solo sirve si necesitas que algún archivo quede en una sola pieza, como una imagen de disco para un emulador o un aparato que lo exija.", "It’s an SSD, an NVMe drive or an SD card, so fragmentation doesn’t slow it down. Defragmenting it only helps when a file has to be in one piece, such as a disk image for an emulator or a device that needs it."),
    ("analysis.top", "Los más troceados", "Most fragmented"),
    ("analysis.badTitle", "La unidad ha tenido fallos", "The drive has had failures"),
    ("analysis.badBody", "El sistema registró errores al leerla o escribirla. Copia lo importante a otro sitio antes de mover nada.", "The system logged errors while reading or writing it. Copy anything important somewhere else before moving anything."),
    ("analysis.pieces", "{n} piezas", "{n} pieces"),
    ("analysis.seeAll", "Ver todos", "Show all"),
    ("analysis.seeFewer", "Ver menos", "Show fewer"),
    ("analysis.listed", "Se muestran los {n} más troceados.", "Showing the {n} most fragmented."),
    ("analysis.consolidate", "Agrupar también el espacio libre", "Also gather the free space"),
    ("analysis.consolidateHelp", "Junta el espacio libre en huecos más grandes. Mueve más datos y tarda más.", "Gathers the free space into larger gaps. Moves more data and takes longer."),
    ("analysis.defrag", "Desfragmentar…", "Defragment…"),
    ("analysis.copy", "Copiar archivos en una pieza…", "Copy files in one piece…"),
    ("analysis.noCopy", "En las unidades NTFS, los archivos se copian con el sistema. Si alguno queda en piezas, desfragmenta la unidad después.", "On NTFS drives, files are copied with the system. If any ends up in pieces, defragment the drive afterwards."),
    ("analysis.refusedTitle", "No se puede desfragmentar todavía", "It can’t be defragmented yet"),
    ("analysis.format", "Formatear…", "Format…"),
    ("error.read", "No se pudo leer la unidad", "The drive could not be read"),
    ("error.oldFat", "Esta unidad solo se puede formatear", "This drive can only be formatted"),
    ("error.work", "No se pudo terminar", "The job couldn’t be finished"),
    ("error.retry", "Probar otra vez", "Try again"),
    ("error.details", "Detalles", "Details"),
    ("error.unfolded", "Desplegado", "Expanded"),
    ("error.folded", "Plegado", "Collapsed"),
    // Screen 3: plan
    ("plan.computing", "Calculando el plan", "Working out the plan"),
    ("plan.computingLead", "XFDefrag simula el trabajo sin escribir nada en la unidad.", "XFDefrag simulates the work without writing anything to the drive."),
    ("plan.title", "Revisa el plan", "Review the plan"),
    ("plan.lead", "Calculado sin escribir nada en la unidad.", "Worked out without writing anything to the drive."),
    ("plan.files", "Archivos y carpetas que deja en una pieza", "Files and folders put in one piece"),
    ("plan.packed", "Movimientos para agrupar", "Moves to gather free space"),
    ("plan.bytes", "Datos que se copian", "Data copied"),
    ("plan.steps", "Pasos", "Steps"),
    ("plan.mark", "Al final anota en la unidad que {n} archivos están en una pieza, sin moverlos.", "At the end it records on the drive that {n} files are in one piece, without moving them."),
    ("plan.mark1", "Al final anota en la unidad que 1 archivo está en una pieza, sin moverlo.", "At the end it records on the drive that 1 file is in one piece, without moving it."),
    ("plan.failed", "{n} archivos no caben en una pieza porque no hay ningún hueco libre tan grande.", "{n} files don’t fit in one piece because there’s no free space that large."),
    ("plan.failed1", "1 archivo no cabe en una pieza porque no hay ningún hueco libre tan grande.", "1 file doesn’t fit in one piece because there’s no free space that large."),
    ("plan.unmount", "La unidad está desmontada. Se vuelve a montar cuando vuelvas a la lista de unidades o cierres la app.", "The drive is unmounted. It’s mounted again when you go back to the list of drives or close the app."),
    ("plan.imageNote", "Ningún otro programa debe usar la imagen mientras XFDefrag trabaja.", "Don’t let any other program use the image while XFDefrag works."),
    ("plan.verify", "Cada archivo se copia y se comprueba antes de cambiarlo de sitio.", "Each file is copied and checked before it’s switched to its new place."),
    ("plan.stop", "Puedes detenerlo cuando quieras. Antes termina el archivo que esté moviendo o, si no quieres esperar, lo deja donde estaba. En los dos casos, todos los archivos quedan enteros.", "You can stop it at any time. It first finishes the file it’s moving or, if you’d rather not wait, leaves it where it was. Either way, every file stays intact."),
    ("plan.unplug", "No desconectes la unidad", "Don’t unplug the drive"),
    ("plan.unplugRest", "hasta que termine.", "until it finishes."),
    ("plan.imageKeep", "No apagues el equipo", "Don’t turn the computer off"),
    ("plan.long", "Son muchos datos y en un disco duro puede tardar horas.", "This is a lot of data, and on a hard disk it can take hours."),
    ("plan.go", "Desfragmentar ahora", "Defragment now"),
    ("plan.nothing", "No hay nada que hacer", "Nothing to do"),
    ("plan.nothingLead", "Todos los archivos están ya en un bloque.", "Every file is already in one block."),
    ("plan.nothingFree", "Todos los archivos están en un bloque y el espacio libre no se puede agrupar más.", "Every file is in one block and the free space can’t be gathered any further."),
    ("plan.stuck", "No se puede mover ningún archivo", "No file can be moved"),
    ("plan.stuckRest", "Vuelve a Unidades: la unidad se monta otra vez y puedes borrar algo para hacer sitio.", "Go back to Drives: the drive is mounted again and you can delete something to make room."),
    // Screen 4: progress
    ("progress.title", "Desfragmentando", "Defragmenting"),
    ("progress.copyTitle", "Copiando en una pieza", "Copying in one piece"),
    ("progress.stoppingTitle", "Deteniendo", "Stopping"),
    ("progress.of", "{a} de {b}", "{a} of {b}"),
    ("progress.copied", "Copiados {a} de {b}", "Copied {a} of {b}"),
    ("progress.verified", "Comprobados {a} de {b}", "Checked {a} of {b}"),
    ("progress.files", "Archivos", "Files"),
    ("progress.file", "Archivo", "File"),
    ("progress.marked", "Marcados", "Marked"),
    ("progress.step", "Paso", "Step"),
    ("progress.speed", "Velocidad", "Speed"),
    ("progress.time", "Tiempo", "Time"),
    ("progress.elapsed", "Tiempo transcurrido", "Time elapsed"),
    ("progress.left", "Tiempo restante", "Time left"),
    ("progress.ofN", "{a} de {b}", "{a} of {b}"),
    ("progress.perSec", "{a}/s", "{a}/s"),
    ("phase.start", "Empezando…", "Starting…"),
    ("phase.defragment", "Desfragmentando", "Defragmenting"),
    ("phase.make_room", "Haciendo sitio para", "Making room for"),
    ("phase.consolidate", "Agrupando el espacio libre: moviendo", "Gathering the free space: moving"),
    ("phase.mark_contiguous", "Marcando los archivos que están en una pieza", "Marking the files that are in one piece"),
    ("phase.done", "Comprobando el resultado…", "Checking the result…"),
    ("phase.copy", "Copiando", "Copying"),
    ("phase.verify", "Comprobando lo copiado", "Checking what was copied"),
    ("progress.unplugTitle", "No desconectes la unidad hasta que termine", "Don’t unplug the drive until it finishes"),
    ("progress.unplugBody", "Si cierras la ventana, XFDefrag te pide confirmación y se detiene sin dejar ningún archivo a medias. Si es un portátil, no cierres la tapa.", "If you close the window, XFDefrag asks first and stops without leaving any file unfinished. On a laptop, keep the lid open."),
    ("progress.stop", "Detener", "Stop"),
    ("progress.stopping", "Deteniendo…", "Stopping…"),
    ("progress.stopHelp", "Se detiene enseguida y deshace el movimiento que esté haciendo. Los archivos quedan enteros.", "It stops right away and undoes the move in progress. Your files stay intact."),
    ("progress.stopFileHelp", "Termina de mover este archivo, para no perder lo hecho, y después se detiene.", "It finishes moving this file, so that no work is lost, and then stops."),
    ("progress.stopNow", "Detener ya", "Stop now"),
    ("progress.stopNowHelp", "«Detener ya» no espera y deja este archivo donde estaba.", "“Stop now” doesn’t wait and leaves this file where it was."),
    ("progress.safeTitle", "Espera para detener de forma segura", "Wait to stop safely"),
    ("progress.safeText", "XFDefrag está terminando de mover este archivo para no perder lo hecho. No desconectes la unidad.", "XFDefrag is finishing this file’s move so that no work is lost. Don’t unplug the drive."),
    ("progress.safeCheck", "Solo falta comprobar la unidad. No la desconectes todavía.", "All that’s left is checking the drive. Don’t unplug it yet."),
    ("progress.safeLeft", "Quedan unos {a}", "About {a} left"),
    ("progress.safeSoon", "Quedan unos segundos", "A few seconds left"),
    ("progress.safeLate", "Esperando a que la unidad termine de escribir…", "Waiting for the drive to finish writing…"),
    ("progress.safeUnknown", "Calculando el tiempo que queda…", "Working out the time left…"),
    ("progress.stopCopyHelp", "Se detiene enseguida y borra lo que lleva copiado de este archivo. Los demás quedan enteros.", "It stops right away and deletes what it has copied of this file. The others stay intact."),
    ("progress.stoppingHelp", "Deshaciendo el movimiento en curso. No desconectes la unidad todavía.", "Undoing the move in progress. Don’t unplug the drive yet."),
    ("progress.stoppingCopyHelp", "Borrando lo que llevaba copiado de este archivo. No desconectes la unidad todavía.", "Deleting what had been copied of this file. Don’t unplug the drive yet."),
    ("phase.last", "Último archivo", "Last file"),
    ("progress.finishing", "Comprobando la unidad…", "Checking the drive…"),
    // Screen 5: result
    ("result.instant", "menos de 1 s", "less than 1 s"),
    ("result.done0", "Ningún archivo en piezas", "No files in pieces"),
    ("result.doneN", "{n} archivos siguen en piezas", "{n} files are still in pieces"),
    ("result.done1", "1 archivo sigue en piezas", "1 file is still in pieces"),
    ("result.lead", "Terminado en {a}.", "Finished in {a}."),
    ("result.mountLater", "La unidad se vuelve a montar cuando vuelvas a la lista de unidades o cierres la app.", "The drive is mounted again when you go back to the list of drives or close the app."),
    ("result.kept", "XFDefrag dejó la unidad sin montar porque encontró un problema. Vuelve a analizarla para ver qué necesita.", "XFDefrag left the drive unmounted because it found a problem. Analyze it again to see what it needs."),
    ("result.keptIo", "La unidad queda sin montar. Para usarla con el sistema, desconéctala y vuelve a conectarla.", "The drive is left unmounted. To use it with the system, unplug it and plug it in again."),
    ("result.stoppedTitle", "Detenido antes de terminar", "Stopped before finishing"),
    ("result.stoppedLead", "Lo detuviste tras {a}. Los archivos están enteros.", "You stopped it after {a}. Your files are intact."),
    ("result.planChanged", "La unidad cambió desde que se calculó el plan, así que XFDefrag se detuvo en cuanto lo notó. Lo que ya había movido sigue movido y los archivos están enteros.", "The drive changed after the plan was worked out, so XFDefrag stopped as soon as it noticed. What it had already moved stays moved, and your files are intact."),
    ("result.canResume", "Puedes seguir cuando quieras.", "You can carry on whenever you like."),
    ("result.before", "Antes", "Before"),
    ("result.now", "Ahora", "Now"),
    ("result.fragFiles", "Archivos en piezas", "Files in pieces"),
    ("result.holes", "Huecos de espacio libre", "Free space gaps"),
    ("result.largest", "Hueco libre más grande", "Largest free space"),
    ("result.copied", "Datos copiados", "Data copied"),
    ("result.consistent", "Después, XFDefrag revisó la estructura de la unidad y no encontró errores.", "XFDefrag then checked the drive’s structure and found no errors."),
    ("result.failed", "{n} archivos no cupieron en una pieza porque no había ningún hueco libre tan grande. Prueba otra vez y, si siguen igual, libera espacio.", "{n} files didn’t fit in one piece because there was no free space that large. Try again, and if they still don’t fit, free up some space."),
    ("result.failed1", "1 archivo no cupo en una pieza porque no había ningún hueco libre tan grande. Prueba otra vez y, si sigue igual, libera espacio.", "1 file didn’t fit in one piece because there was no free space that large. Try again, and if it still doesn’t fit, free up some space."),
    ("result.failedNtfs", "{n} archivos no se pudieron dejar en una pieza: no hay un hueco libre tan grande, o la tabla de la unidad no tiene sitio para anotar el cambio. Prueba otra vez y, si siguen igual, libera espacio.", "{n} files couldn’t be put in one piece: there’s no free space that large, or the drive’s table has no room to record the change. Try again, and if they’re still in pieces, free up some space."),
    ("result.failedNtfs1", "1 archivo no se pudo dejar en una pieza: no hay un hueco libre tan grande, o la tabla de la unidad no tiene sitio para anotar el cambio. Prueba otra vez y, si sigue igual, libera espacio.", "1 file couldn’t be put in one piece: there’s no free space that large, or the drive’s table has no room to record the change. Try again, and if it’s still in pieces, free up some space."),
    ("result.unread", "El trabajo terminó, pero la unidad no se pudo volver a leer.", "The job finished, but the drive couldn’t be read again."),
    ("result.resume", "Seguir desfragmentando…", "Carry on defragmenting…"),
    ("result.copyTitles", "Copiados, cada uno en una pieza", "Copied, each in one piece"),
    ("result.copyTitle", "Copiado en una pieza", "Copied in one piece"),
    ("result.copyLead", "{a} está en {b}, en un solo bloque.", "{a} is in {b}, in a single block."),
    ("result.copySome", "Copia terminada, con archivos sin copiar", "Copy finished, with files not copied"),
    ("result.copyNone", "No se ha copiado ninguno de los {b} archivos.", "None of the {b} files has been copied."),
    ("result.copyQueue", "Copiados {a} de {b} archivos en {c}, cada uno en un solo bloque.", "Copied {a} of {b} files to {c}, each one in a single block."),
    ("result.copyUndone", "El que estaba a medias no se copió.", "The one in progress wasn’t copied."),
    ("result.copyAllWaiting", "Siguen en la cola.", "They are still in the queue."),
    ("result.copyWaiting", "Los que faltan siguen en la cola.", "The rest are still in the queue."),
    ("result.copyRest", "Volver a la cola…", "Back to the queue…"),
    ("result.copyStopped", "Copia detenida", "Copy stopped"),
    ("result.copyStoppedLead", "El archivo no se copió y los demás están intactos.", "The file wasn’t copied, and your other files are untouched."),
    ("result.copyAnother", "Copiar más archivos…", "Copy more files…"),
    ("result.size", "Tamaño", "Size"),
    // Screen 6: recover
    ("recover.badge", "Operación interrumpida", "Interrupted operation"),
    ("recover.headline", "La última operación de XFDefrag en esta unidad no terminó", "XFDefrag’s last operation on this drive didn’t finish"),
    ("recover.p1", "Una desfragmentación o una copia se cortó a mitad, por ejemplo porque se fue la luz, se desconectó la unidad o se cerró el programa a la fuerza.", "A defragmentation or a copy was cut off halfway, for example because the power went out, the drive was unplugged or the program was force-closed."),
    ("recover.clean", "Después, el sistema la marcó como correcta al conectarla, pero el diario de XFDefrag muestra que el trabajo no terminó.", "The system then marked it as fine when it was plugged in, but the XFDefrag journal shows the work did not finish."),
    ("recover.p2strong", "Tus archivos están enteros.", "Your files are intact."),
    ("recover.p2", "Cada uno sigue en su sitio anterior o ya está completo en el nuevo, y ninguno quedó a medias.", "Each one is either still in its old place or already complete in the new one, and none was left unfinished."),
    ("recover.what", "Qué hace la reparación", "What the repair does"),
    ("recover.s1", "Deshace el último cambio si quedó a medio escribir", "Undoes the last change if it was half-written"),
    ("recover.s1b", "Usa el diario que XFDefrag guarda en este ordenador y en la propia unidad.", "It uses the journal XFDefrag keeps on this computer and on the drive itself."),
    ("recover.s2", "Libera el espacio reservado que ya no usa ningún archivo", "Frees the reserved space that no file uses any more"),
    ("recover.s3", "Deja el volumen marcado como limpio", "Marks the volume as clean"),
    ("recover.s3b", "Después puedes analizarlo y desfragmentarlo otra vez.", "Then you can analyze it and defragment it again."),
    ("recover.title", "Hay que repararla", "It needs repairing"),
    ("recover.lead", "La reparación no toca el contenido de tus archivos. Hasta que la hagas, no se puede hacer nada más con esta unidad.", "The repair doesn’t touch the contents of your files. Until you run it, nothing else can be done with this drive."),
    ("recover.goingLead", "La reparación no toca el contenido de tus archivos. No desconectes la unidad hasta que termine.", "The repair doesn’t touch the contents of your files. Don’t unplug the drive until it finishes."),
    ("recover.reconnect", "Primero vuelve a conectar la unidad.", "First, plug the drive back in."),
    ("recover.go", "Reparar ahora", "Repair now"),
    ("recover.going", "Reparando…", "Repairing…"),
    ("recover.failed", "No se pudo reparar", "The repair failed"),
    ("fsck.title", "XFDefrag no puede repararla", "XFDefrag can’t repair it"),
    ("recover.copied", "Después, mira si el archivo que copiabas ya está en la unidad antes de copiarlo otra vez.", "Afterwards, check whether the file you were copying is already on the drive before copying it again."),
    ("repaired.title", "Unidad reparada", "Drive repaired"),
    ("repaired.undone", "Se deshizo el último paso, que quedó a medio escribir.", "The last step was half-written, so it was undone."),
    ("repaired.kept", "El sistema ya había cambiado la unidad, así que XFDefrag dejó el último paso como estaba y comprobó que todo está en orden.", "The system had already changed the drive, so XFDefrag left the last step as it was and checked that everything is in order."),
    ("repaired.done", "El último paso ya estaba completo o no había empezado.", "The last step was already complete or hadn’t started."),
    ("repaired.freed", "Se liberó el espacio que la operación cortada dejó reservado.", "The space the interrupted operation had reserved was freed."),
    ("formatted.title", "Unidad formateada", "Drive formatted"),
    ("formatted.body", "Ahora es una unidad {a} vacía, con clústeres de {b}.", "It is now an empty {a} drive with {b} clusters."),
    ("dirty.badge", "Marcada como sucia", "Marked as dirty"),
    ("dirty.headline", "La unidad no se cerró bien la última vez", "The drive wasn’t closed properly last time"),
    ("dirty.p1", "Está marcada como «sucia» porque se desconectó sin expulsarla o el equipo se apagó con ella montada. XFDefrag no ha encontrado ningún trabajo suyo a medias. Si la estabas usando con XFDefrag en otro ordenador, ábrela antes allí.", "It’s marked as “dirty” because it was unplugged without ejecting it, or the computer shut down with it mounted. XFDefrag found no unfinished work of its own. If you were using it with XFDefrag on another computer, open it there first."),
    ("dirty.p2strong", "Antes de desfragmentarla, repárala con el sistema.", "Before defragmenting it, repair it with the system."),
    ("dirty.p2", "El sistema corrige los errores que haya en la estructura del volumen.", "The system fixes any errors in the structure of the volume."),
    ("dirty.how", "Cómo repararla", "How to repair it"),
    ("dirty.linux", "En Linux", "On Linux"),
    ("dirty.linuxHow", "Con la unidad desmontada:", "With the drive unmounted:"),
    ("dirty.linuxOr", "(o {a} si es exFAT).", "(or {a} for exFAT)."),
    ("dirty.mac", "En macOS", "On macOS"),
    ("dirty.macHow", "Abre Utilidad de Discos, elige la unidad y pulsa Primeros auxilios.", "Open Disk Utility, choose the drive and click First Aid."),
    ("dirty.windows", "En Windows", "On Windows"),
    ("dirty.windowsHow", "NTFS solo se repara del todo en Windows. Conéctala a un ordenador con Windows, abre el símbolo del sistema como administrador y escribe esto, con la letra que le toque a la unidad:", "Only Windows can fully repair NTFS. Plug it into a Windows computer, open Command Prompt as administrator and type this, with the letter the drive gets:"),
    ("dirty.windowsHere", "Abre el símbolo del sistema como administrador y escribe esto:", "Open Command Prompt as administrator and type this:"),
    ("dirty.title", "Repárala con el sistema", "Repair it with the system"),
    ("dirty.lead", "XFDefrag no trabaja sobre una unidad sucia. Cuando la repares, vuelve a analizarla y el sistema te pedirá permiso otra vez.", "XFDefrag doesn’t work on a dirty drive. Once you’ve repaired it, analyze it again and the system will ask for permission again."),
    ("fsck.p1", "XFDefrag no puede terminar la reparación porque el volumen cambió después del corte, porque no se puede leer o porque el diario que necesita está incompleto.", "XFDefrag can’t finish the repair because the volume changed after the interruption, it can’t be read, or the journal it needs is incomplete."),
    // Screen 7: copy
    ("copy.title", "Copiar archivos en una pieza", "Copy files in one piece"),
    ("copy.lead", "Útil para imágenes .iso o .img y discos virtuales.", "Useful for .iso or .img images and virtual disks."),
    ("copy.file", "Archivos", "Files"),
    ("copy.pick", "Elegir archivos…", "Choose files…"),
    ("copy.add", "Añadir más archivos…", "Add more files…"),
    ("copy.remove", "Quitar {a} de la cola", "Remove {a} from the queue"),
    ("copy.in", "{a}, en {b}", "{a}, in {b}"),
    ("copy.dest", "Carpeta de destino en {a}", "Destination folder on {a}"),
    ("copy.destHere", "Carpeta de destino en la unidad", "Destination folder on the drive"),
    ("copy.root", "/ (carpeta principal)", "/ (top folder)"),
    ("copy.rootOf", "la carpeta principal de {a}", "the top folder of {a}"),
    ("copy.replace", "Reemplazar si ya existe", "Replace it if it exists"),
    ("copy.gap", "Hueco", "Gap"),
    ("copy.gapOf", "{a} libres", "{a} free"),
    ("copy.gapsHere", "{n} huecos; el menor, {a}. Otro clic: el siguiente.", "{n} gaps; the smallest, {a}. Click again for the next one."),
    ("copy.gapNth", "Hueco {n} de los {m} donde cabe", "Gap {n} of the {m} it fits in"),
    ("copy.gapOnly", "El único hueco donde cabe", "The only gap it fits in"),
    ("copy.gapAuto", "Es el más pequeño donde cabe. Para cambiarlo, haz clic en otro en el mapa.", "It’s the smallest one it fits in. To change it, click another one on the map."),
    ("copy.gapReset", "Volver al más pequeño", "Back to the smallest"),
    ("copy.gapPrev", "Hueco anterior", "Previous gap"),
    ("copy.gapNext", "Hueco siguiente", "Next gap"),
    ("copy.fits", "Cabe en una pieza.", "It fits in one piece."),
    ("copy.fitAll", "Caben los {n}, cada uno en una pieza.", "All {n} fit, each in one piece."),
    ("copy.fitBoth", "Caben los dos, cada uno en una pieza.", "Both fit, each in one piece."),
    ("copy.fitAllRest", "Se copian uno detrás de otro, del más grande al más pequeño.", "They are copied one after another, from largest to smallest."),
    ("copy.noFit", "No cabe en una pieza.", "It doesn’t fit in one piece."),
    ("copy.noFitRest", "El hueco libre más grande es de {a}. Desfragmenta agrupando el espacio libre, o libera espacio.", "The largest free space is {a}. Defragment and gather the free space, or free up some space."),
    ("copy.noFitFree", "Solo quedan {a} libres. Libera espacio y prueba otra vez.", "There’s only {a} free. Free up some space and try again."),
    ("copy.noRoom", "No queda espacio libre en la unidad. Borra algo y prueba otra vez.", "There’s no free space left on the drive. Delete something and try again."),
    ("copy.tooLarge", "Demasiado grande para FAT32.", "Too large for FAT32."),
    ("copy.tooLargeRest", "FAT32 no admite archivos de 4 GiB (4,29 GB) o más; exFAT sí.", "FAT32 doesn’t allow files of 4 GiB (4.29 GB) or more; exFAT does."),
    ("obstacle.no_space", "No cabe en una pieza", "Doesn’t fit in one piece"),
    ("obstacle.folder", "Hay una carpeta con ese nombre", "There’s a folder with that name"),
    ("obstacle.bad_name", "El nombre no vale en FAT ni exFAT", "The name isn’t valid on FAT or exFAT"),
    ("obstacle.too_large", "Demasiado grande para FAT32", "Too large for FAT32"),
    ("obstacle.same_name", "Se llama igual que otro de la cola", "Same name as another file in the queue"),
    ("stops.no_space", "no cabe en una pieza en el espacio que queda. Quítalo, desfragmenta agrupando el espacio libre, o libera espacio.", "it doesn’t fit in one piece in the space that’s left. Remove it, defragment and gather the free space, or free up some space."),
    ("stops.same_name", "se llama igual que otro de la cola y van a la misma carpeta. Quita uno de los dos.", "it has the same name as another file in the queue, and they go to the same folder. Remove one of them."),
    ("stops.folder", "en el destino hay una carpeta con ese nombre. Cambia el nombre del archivo o elige otra carpeta.", "there’s a folder with that name at the destination. Rename the file or choose another folder."),
    ("stops.bad_name", r#"un nombre no puede llevar " * / : < > ? \ | ni acabar en punto o espacio. Cámbialo y añade el archivo otra vez."#, r#"a name can’t contain " * / : < > ? \ | or end in a dot or a space. Change it and add the file again."#),
    ("stops.too_large", "FAT32 no admite archivos de 4 GiB (4,29 GB) o más; exFAT sí. Quítalo de la cola.", "FAT32 doesn’t allow files of 4 GiB (4.29 GB) or more; exFAT does. Remove it from the queue."),
    ("copy.cut", "Copiados antes del fallo: {a} de {b} archivos, enteros en la unidad. Los demás siguen en la cola.", "Copied before the failure: {a} of {b} files, complete on the drive. The rest are still in the queue."),
    ("copy.go", "Copiar en una pieza", "Copy in one piece"),
    ("copy.goReplace", "Reemplazar y copiar…", "Replace and copy…"),
    ("copy.exists", "Ya hay otro con ese nombre.", "There’s already one with that name."),
    ("copy.existMany", "{n} ya están en la unidad.", "{n} are already on the drive."),
    ("copy.existManyRest", "Puedes reemplazarlos o quitarlos de la cola.", "You can replace them or remove them from the queue."),
    ("copy.existsRest", "Puedes reemplazarlo o quitarlo de la cola.", "You can replace it or remove it from the queue."),
    ("copy.askOne", "¿Reemplazar este archivo de la unidad?", "Replace this file on the drive?"),
    ("copy.askMany", "¿Reemplazar estos {n} archivos de la unidad?", "Replace these {n} files on the drive?"),
    ("copy.askBody", "Lo que hay ahora en la unidad con ese nombre se borra. No se puede deshacer.", "Whatever is on the drive under that name is erased. This can’t be undone."),
    ("copy.askKeep", "No reemplazar", "Don’t replace"),
    ("copy.askGo", "Reemplazar y copiar", "Replace and copy"),
    ("copy.none", "No se copió nada. El motivo está en la lista.", "Nothing was copied. The list says why."),
    ("copy.error", "No se pudo copiar", "Couldn’t copy the file"),
    // Screen 8: format
    ("format.badge", "Borra todo", "Erases everything"),
    ("format.headline", "Formatear {a}", "Format {a}"),
    ("format.p1", "Formatear crea un sistema de archivos nuevo y vacío. Se pierde todo lo que hay en la unidad, así que copia antes lo que quieras conservar.", "Formatting makes a new, empty file system. Everything on the drive is lost, so first copy anything you want to keep."),
    ("format.which", "Qué elegir", "Which to choose"),
    ("format.exfat", "Para unidades de cualquier tamaño. Admite archivos de 4 GiB o más. Lo leen Windows, macOS, Linux y muchos televisores y consolas recientes.", "For drives of any size. Takes files of 4 GiB and over. Windows, macOS, Linux and many recent TVs and consoles read it."),
    ("format.fat32", "Lo lee casi cualquier aparato, también los antiguos. No admite archivos de 4 GiB o más ni clústeres de más de 64 KB.", "Almost any device reads it, old ones too. No files of 4 GiB or more, and no clusters above 64 KB."),
    ("format.ntfs", "Es el de los discos de Windows. Admite archivos de 4 GiB o más. Linux también escribe en él, pero macOS solo lo lee y muchos televisores y consolas no lo admiten.", "The one Windows disks use. Takes files of 4 GiB and over. Linux can write to it too, but macOS can only read it, and many TVs and consoles don’t support it."),
    ("format.clusterTitle", "Tamaño de clúster", "Cluster size"),
    ("format.cluster", "Es el bloque más pequeño que puede ocupar un archivo. Con clústeres grandes, cada archivo pequeño desperdicia más espacio; con clústeres pequeños, la tabla de la unidad crece. El recomendado va bien casi siempre.", "The smallest block a file can take. Large clusters waste more space on each small file; small ones make the drive’s table bigger. The recommended size suits almost every drive."),
    ("format.title", "Elige cómo formatearla", "Choose how to format it"),
    ("format.lead", "No se escribe nada hasta que lo confirmes.", "Nothing is written until you confirm."),
    ("format.opening", "Abriendo la unidad…", "Opening the drive…"),
    ("format.progressLead", "Lo que había en la unidad ya no se puede recuperar.", "What was on the drive can no longer be recovered."),
    ("format.half", "El formateo se quedó a medias y lo que había en la unidad puede haberse perdido. Formatéala otra vez.", "Formatting stopped halfway, and what was on the drive may be lost. Format it again."),
    ("format.reading", "Mirando qué tamaños caben en la unidad…", "Checking which sizes fit the drive…"),
    ("format.fs", "Sistema de archivos", "File system"),
    ("format.exfatShort", "Archivos de cualquier tamaño", "Files of any size"),
    ("format.fat32Short", "Lo lee casi todo", "Works almost everywhere"),
    ("format.ntfsShort", "Para Windows; macOS solo lo lee", "For Windows; macOS only reads it"),
    ("format.noFit", "No cabe en esta unidad", "Doesn’t fit this drive"),
    ("format.unit", "Tamaño de clúster", "Cluster size"),
    ("format.recommended", "recomendado", "recommended"),
    ("format.why.fat32", "FAT32 no admite clústeres de más de 64 KB", "FAT32 has no clusters above 64 KB"),
    ("format.why.ntfs", "Con más de 64 KB, solo lo leería Windows", "Above 64 KB, only Windows could read it"),
    ("format.why.sector", "Más pequeño que un sector de la unidad", "Smaller than one sector of the drive"),
    ("format.why.tooSmall", "La unidad es demasiado pequeña para este tamaño", "The drive is too small for this size"),
    ("format.why.tooBig", "La unidad es demasiado grande para este tamaño", "The drive is too large for this size"),
    ("format.label", "Nombre", "Name"),
    ("format.labelFat32", r#"Hasta 11 caracteres, sin acentos ni " * + , . / : ; < = > ? [ \ ] |. Se guarda en mayúsculas."#, r#"Up to 11 characters, no accents or " * + , . / : ; < = > ? [ \ ] |. Saved in capitals."#),
    ("format.labelBad", "Ese nombre no vale. {a}", "That name can’t be used. {a}"),
    ("format.labelExfat", r#"Hasta 11 caracteres, sin " * / : < > ? \ |"#, r#"Up to 11 characters, without " * / : < > ? \ |"#),
    ("format.labelNtfs", r#"Hasta 32 caracteres, sin " * / : < > ? \ |"#, r#"Up to 32 characters, without " * / : < > ? \ |"#),
    ("format.go", "Formatear…", "Format…"),
    ("format.going", "Formateando…", "Formatting…"),
    ("format.progress", "{a} escrito", "{a} written"),
    ("format.error", "No se pudo formatear", "Couldn’t format the drive"),
    ("format.askTitle", "¿Borrar todo lo que hay en {a}?", "Erase everything on {a}?"),
    ("format.askBody", "Se formatea en {a} con clústeres de {b}. No se puede deshacer.", "It is formatted as {a} with {b} clusters. This can’t be undone."),
    ("format.askKeep", "Cancelar", "Cancel"),
    ("format.askGo", "Borrar y formatear", "Erase and format"),
    // Closing with work in progress
    ("close.title", "¿Detener y cerrar?", "Stop and close?"),
    ("close.body", "XFDefrag deshace el movimiento en curso, deja la unidad en orden y se cierra. Los archivos quedan enteros.", "XFDefrag undoes the move in progress, leaves the drive in order and closes. Your files stay intact."),
    ("close.copying", "XFDefrag borra lo que lleva copiado de este archivo, deja la unidad en orden y se cierra. Los demás quedan enteros.", "XFDefrag deletes what it has copied of this file, leaves the drive in order and closes. The others stay intact."),
    ("close.reading", "XFDefrag deja de leer la unidad y se cierra.", "XFDefrag stops reading the drive and closes."),
    ("close.asking", "Responde antes a la ventana en la que el sistema te pide permiso. Después XFDefrag se cierra.", "First answer the window where the system asks for permission. XFDefrag closes after that."),
    ("close.finishTitle", "¿Cerrar al terminar?", "Close when it finishes?"),
    ("close.formatting", "El formateo ya ha empezado y no se puede deshacer: lo que había en la unidad se pierde. XFDefrag lo termina y se cierra.", "Formatting has already started and can’t be undone: what was on the drive is lost. XFDefrag finishes it and closes."),
    ("close.repairing", "XFDefrag termina la reparación y se cierra.", "XFDefrag finishes the repair and closes."),
    ("close.finish", "Terminar y cerrar", "Finish and close"),
    ("close.finishing", "Terminando…", "Finishing…"),
    ("close.keep", "Seguir", "Keep going"),
    ("close.stop", "Detener y cerrar", "Stop and close"),
    ("close.waiting", "Deteniendo…", "Stopping…"),
    // Errors (the codes of the engine and the app)
    ("err.not_found", "La unidad ya no está conectada. Si la has vuelto a conectar, elígela otra vez en la lista.", "The drive is no longer connected. If you have plugged it in again, choose it again from the list."),
    ("err.not_device", "Eso no es una unidad ni una imagen de disco.", "That’s not a drive or a disk image."),
    ("err.other_drive", "Esta no es la unidad que elegiste, o se ha formateado después. Por si acaso, no se escribe en ella. Conecta la de antes y prueba otra vez, o vuelve a la lista y elige esta.", "This isn’t the drive you chose, or it has been formatted since. To be safe, nothing is written to it. Plug the first one back in and try again, or go back to the list and choose this one."),
    ("err.image_gone", "El archivo de la imagen ya no está donde estaba. Si está en otro disco, conéctalo y prueba otra vez.", "The image file is no longer where it was. If it is on another disk, connect it and try again."),
    ("err.permission_image", "No hay permiso para leer el archivo de la imagen o para escribir en él. Da los dos permisos al archivo o copia la imagen a otra carpeta.", "There’s no permission to read the image file or to write to it. Grant both, or copy the image to another folder."),
    ("err.image_on_fat", "Esta imagen está dentro de una unidad FAT o exFAT montada, y XFDefrag trabajaría sobre esa unidad en vez de sobre la imagen. Copia la imagen a otra unidad y ábrela desde allí.", "This image is inside a mounted FAT or exFAT drive, and XFDefrag would work on that drive instead of the image. Copy the image to another drive and open it from there."),
    ("err.not_fat", "No tiene un sistema de archivos FAT, exFAT ni NTFS.", "It doesn’t have a FAT, exFAT or NTFS file system."),
    ("err.unsupported", "XFDefrag no admite este tipo de FAT, exFAT o NTFS.", "XFDefrag doesn’t support this kind of FAT, exFAT or NTFS."),
    ("err.old_fat", "Es una unidad FAT12 o FAT16, y XFDefrag solo desfragmenta FAT32, exFAT y NTFS. Al formatearla se borra todo. Para conservar tus archivos, usa la versión 1.4, que todavía la admite.", "It’s a FAT12 or FAT16 drive, and XFDefrag only defragments FAT32, exFAT and NTFS. Formatting it erases everything. To keep your files, use version 1.4, which still supports it."),
    ("err.hibernated", "Windows está hibernado en esta unidad, o se apagó con el inicio rápido, y espera encontrarlo todo como lo dejó. Arranca Windows, elige Reiniciar y vuelve a analizar la unidad.", "Windows is hibernated on this drive, or it was shut down with fast startup, and it expects to find everything as it left it. Start Windows, choose Restart and analyze the drive again."),
    ("err.ntfs_log", "La última vez que se usó, Windows dejó cambios a medias en esta unidad. Conéctala a un ordenador con Windows, espera a que se abra, expúlsala y vuelve a analizarla.", "The last time it was used, Windows left unfinished changes on this drive. Plug it into a Windows computer, wait for it to open, eject it and analyze it again."),
    ("err.snapshots", "Tiene puntos de restauración o versiones anteriores de Windows, que se perderían al mover los archivos. Bórralos en Windows, en Protección del sistema, y vuelve a analizarla.", "It has Windows restore points or previous versions, which would be lost if files were moved. Delete them on Windows, under System Protection, and analyze the drive again."),
    ("err.several_partitions", "Tiene varias particiones FAT, exFAT o NTFS, o alguna que no se puede leer. Elige una partición, no el disco entero.", "It has several FAT, exFAT or NTFS partitions, or one that can’t be read. Choose a partition, not the whole disk."),
    ("err.mounted", "La unidad está montada y hay que desmontarla primero.", "The drive is mounted. Unmount it first."),
    ("err.unmount_failed", "No se pudo desmontar la unidad. Cierra los programas que la estén usando y prueba otra vez. Si sigue igual, expúlsala desde el sistema y vuelve a conectarla.", "The drive couldn’t be unmounted. Close the programs using it and try again. If that doesn’t help, eject it from the system and plug it in again."),
    ("err.in_use", "No se pudo desmontar la unidad: la está usando «{b}». Si es un programa tuyo, ciérralo; si es del sistema, espera un poco. Después, prueba otra vez.", "The drive couldn’t be unmounted: “{b}” is using it. If it’s a program of yours, close it; if it’s part of the system, wait a little. Then try again."),
    ("err.permission", "El sistema no da permiso para abrir {a}. Puede que tu usuario no tenga acceso o que no haya una ventana para pedir la contraseña.", "The system doesn’t allow opening {a}. Your user may not have access, or there may be no window to ask for the password."),
    ("err.cancelled", "No se dio permiso para volver a abrir la unidad.", "Permission to open the drive again wasn’t given."),
    ("err.read_only", "Está protegida contra escritura. Quita la pestaña de protección, si la tiene, y prueba otra vez.", "It’s write-protected. Turn off its lock switch, if it has one, and try again."),
    ("err.busy", "Otro programa está usando la unidad. Ciérralo y prueba otra vez.", "Another program is using the drive. Close it and try again."),
    ("err.encrypted", "La unidad está cifrada con BitLocker y XFDefrag no puede trabajar con ella.", "The drive is encrypted with BitLocker, and XFDefrag can’t work on it."),
    ("err.app_on_drive", "XFDefrag está guardado en esta unidad y no puede trabajar con ella mientras se ejecuta desde ahí. Cópialo a otra unidad y ábrelo desde la copia.", "XFDefrag is stored on this drive and can’t work on it while running from there. Copy it to another drive and open the copy."),
    ("err.dirty", "La unidad está marcada como sucia. Repárala primero con el sistema.", "The drive is marked as dirty. Repair it with the system first."),
    ("err.inconsistent", "La estructura del volumen tiene errores. La unidad queda sin montar: repárala con el sistema (fsck, Primeros auxilios o, si es NTFS, chkdsk en Windows) y prueba otra vez.", "The structure of the volume has errors. The drive is left unmounted: repair it with the system (fsck, First Aid or, for NTFS, chkdsk on Windows) and try again."),
    ("err.io", "Error de lectura o escritura en la unidad. Mira que esté bien conectada y prueba otra vez; si sigue igual, puede estar dañada.", "Read or write error on the drive. Check that it’s properly connected and try again. If nothing changes, it may be damaged."),
    ("err.journal", "El diario de recuperación que se guarda en la unidad está incompleto. Abre XFDefrag en el ordenador que empezó el trabajo. Si ya no puedes, repara la unidad con el sistema.", "The recovery journal kept on the drive is incomplete. Open XFDefrag on the computer that started the job. If you no longer can, repair the drive with the system."),
    ("err.journal_write", "No se pudo guardar el diario de recuperación en este ordenador. Mira si el disco está lleno o si falta permiso en la carpeta de XFDefrag. La unidad está bien.", "The recovery journal couldn’t be saved on this computer. Check whether the disk is full or XFDefrag’s folder lacks permission. The drive is fine."),
    ("err.journal_stale", "La unidad cambió desde el último trabajo hecho en este ordenador. Abre XFDefrag en el último ordenador donde la usaste. Si ya no puedes, repárala con el sistema.", "The drive has changed since the last job done on this computer. Open XFDefrag on the last computer you used it with. If you no longer can, repair it with the system."),
    ("err.no_such_file", "El archivo o la carpeta no existe, o no es un archivo normal.", "The file or folder doesn’t exist, or isn’t a regular file."),
    ("err.no_folder", "La carpeta de destino ya no está en la unidad. Elige otra.", "The destination folder is no longer on the drive. Choose another."),
    ("err.source_on_dest", "Este archivo ya está en {a}. Para dejarlo en una pieza, desfragmenta la unidad en vez de copiarlo.", "This file is already on {a}. To put it in one piece, defragment the drive instead of copying it."),
    ("err.source_permission", "No tienes permiso para leer el archivo que quieres copiar.", "You don’t have permission to read the file you want to copy."),
    ("err.source_io", "No se pudo leer el archivo que quieres copiar, o cambió mientras se copiaba. El problema no es de la unidad.", "The file you want to copy couldn’t be read, or it changed while it was being copied. The problem isn’t the drive."),
    ("err.fd_mismatch", "La unidad que abrió el sistema no es la elegida.", "The drive the system opened isn’t the one chosen."),
    ("err.exists", "Ya hay un archivo con ese nombre.", "There’s already a file with that name."),
    ("err.exists_kept", "Ese nombre ya lo tiene una carpeta, o un archivo que usa XFDefrag, y no se puede reemplazar. Cambia el nombre del archivo o elige otra carpeta de destino.", "A folder, or a file XFDefrag uses, already has that name and can’t be replaced. Rename the file or choose another destination folder."),
    ("err.no_space", "No hay un hueco libre tan grande, o la carpeta de destino no admite más entradas.", "There’s no free space that large, or the destination folder can’t hold more entries."),
    ("err.gap_taken", "El archivo ya no cabe en ese hueco, porque creció o porque el hueco se ocupó. No se escribió nada. Mira dónde cabe ahora y copia otra vez.", "The file no longer fits in that gap, because it grew or the gap was taken. Nothing was written. Check where it fits now and copy again."),
    ("err.too_large", "FAT32 no admite archivos de 4 GiB (4,29 GB) o más.", "FAT32 doesn’t allow files of 4 GiB (4.29 GB) or more."),
    ("err.invalid_name", r#"El nombre no vale en FAT ni exFAT: no puede llevar " * / : < > ? \ | ni acabar en punto o espacio. Cámbialo y añade el archivo otra vez."#, r#"The name isn’t valid on FAT or exFAT: it can’t contain " * / : < > ? \ | or end in a dot or a space. Change it and add the file again."#),
    ("err.cluster_size", "Ese tamaño de clúster no cabe en esta unidad con este sistema de archivos.", "That cluster size doesn’t fit this drive with this file system."),
    ("err.bad_label", "El nombre no vale para este sistema de archivos.", "The name isn’t valid for this file system."),
    ("err.usage", "XFDefrag no entendió la orden. Es un fallo de la app. Avísanos en GitHub con los detalles.", "XFDefrag didn’t understand the command. This is a bug in the app. Please report it on GitHub with the details."),
    ("err.no_udisks", "udisks2 no responde o no está instalado.", "udisks2 isn’t answering or isn’t installed."),
    ("err.not_open", "La unidad no responde: se desconectó o no se puede leer. Desconéctala, vuelve a conectarla y prueba otra vez.", "The drive isn’t answering: it was disconnected or can’t be read. Unplug it, plug it in again and retry."),
    ("err.open_failed", "No se pudo abrir la unidad. Si es una tarjeta SD, mira que no tenga puesta la pestaña de protección.", "The drive couldn’t be opened. If it’s an SD card, check that its lock switch is off."),
    ("err.remount_failed", "XFDefrag ya ha terminado con ella, pero el sistema no la monta. Desconéctala y vuelve a conectarla.", "XFDefrag is done with it, but the system won’t mount it. Unplug it and plug it in again."),
    ("err.busy_app", "Ya hay un trabajo en marcha.", "A job is already running."),
    ("err.plan_changed", "La unidad cambió desde que se calculó el plan, así que XFDefrag se detuvo antes de empezar. Vuelve a analizarla.", "The drive changed after the plan was worked out, so XFDefrag stopped before starting. Analyze it again."),
    ("err.crashed", "El trabajo se cortó de repente por un fallo de XFDefrag.", "The job stopped suddenly because of a bug in XFDefrag."),
    ("err.error", "Error inesperado.", "Unexpected error."),
    // Only in this app, because the file chooser belongs to the system
    ("drives.imageError", "No se pudo abrir la imagen", "Couldn’t open the image"),
    ("err.no_dialog", "El sistema no tiene con qué mostrar el selector de archivos. Instala xdg-desktop-portal o zenity y prueba otra vez.", "The system has nothing to show a file chooser with. Install xdg-desktop-portal or zenity and try again."),
    // The right-click menu in the drive name field
    ("edit.cut", "Cortar", "Cut"),
    ("edit.copy", "Copiar", "Copy"),
    ("edit.paste", "Pegar", "Paste"),
    ("edit.all", "Seleccionar todo", "Select all"),
    // The macOS menu
    ("menu.quit", "Salir de XFDefrag", "Quit XFDefrag"),
    ("menu.about", "Acerca de XFDefrag", "About XFDefrag"),
    ("menu.services", "Servicios", "Services"),
    ("menu.hide", "Ocultar XFDefrag", "Hide XFDefrag"),
    ("menu.hideOthers", "Ocultar otros", "Hide Others"),
    ("menu.showAll", "Mostrar todo", "Show All"),
    ("menu.edit", "Edición", "Edit"),
    ("menu.window", "Ventana", "Window"),
    ("menu.minimize", "Minimizar", "Minimize"),
    ("menu.zoom", "Zoom", "Zoom"),
    ("menu.fullscreen", "Pantalla completa", "Full Screen"),
    ("menu.close", "Cerrar ventana", "Close Window"),
];

/// The ones that are different on Windows, where drives have a letter and are
/// not mounted by hand.
#[rustfmt::skip]
const WINDOWS: &[(&str, &str, &str)] = &[
    ("drives.mountedAt", "unidad {a}", "drive {a}"),
    ("drives.notMounted", "sin letra", "no letter"),
    ("analysis.askingLead", "Windows te pide permiso para usarla. Mientras XFDefrag la tenga abierta, ningún otro programa puede usarla.", "Windows asks for your permission to use it. While XFDefrag has it open, no other program can use it."),
    ("plan.unmount", "XFDefrag tiene la unidad reservada. Los demás programas podrán usarla cuando vuelvas a la lista de unidades o cierres la app.", "XFDefrag has reserved the drive. Other programs can use it again when you go back to the list of drives or close the app."),
    ("result.mountLater", "Los demás programas podrán usar la unidad cuando vuelvas a la lista de unidades o cierres la app.", "Other programs can use the drive again when you go back to the list of drives or close the app."),
    ("dirty.windowsHow", "Ponle una letra a la imagen con un programa que monte imágenes de disco, abre el símbolo del sistema como administrador y escribe esto, con esa letra:", "Give the image a letter with a program that mounts disk images, open Command Prompt as administrator and type this, with that letter:"),
    ("err.permission", "Windows no da permiso para abrir {a}. Prueba con un usuario administrador.", "Windows doesn’t allow opening {a}. Try with an administrator account."),
    ("err.busy", "Otro programa está usando la unidad. Cierra los archivos y las ventanas que tengas abiertos en ella y prueba otra vez.", "Another program is using the drive. Close the files and windows you have open on it and try again."),
    ("err.inconsistent", "La estructura del volumen tiene errores. Repara la unidad con chkdsk y prueba otra vez.", "The structure of the volume has errors. Repair the drive with chkdsk and try again."),
    ("err.ntfs_log", "La última vez que se usó quedaron cambios a medias en esta unidad. Ábrela en el Explorador de archivos, expúlsala, vuelve a conectarla y analízala otra vez.", "The last time it was used, unfinished changes were left on this drive. Open it in File Explorer, eject it, plug it in again and analyze it once more."),
    ("err.remount_failed", "XFDefrag ya ha terminado con ella, pero Windows no la abre. Desconéctala y vuelve a conectarla.", "XFDefrag is done with it, but Windows won’t open it. Unplug it and plug it in again."),
];

/// The position in a list that matches the typed text. It is the next item
/// after `at` that starts with it, or whose last part does (folders are whole
/// paths). Repeating a letter goes on to the next match, and an empty text is
/// never chosen. It returns -1 if there is none, and -2 if there is none and
/// the last key writes nothing.
pub fn seek<S: AsRef<str>>(texts: &[S], typed: &str, at: i32) -> i32 {
    // the keys that write nothing arrive as control characters or from the
    // private area
    let nothing = |c: &char| c.is_control() || ('\u{e000}'..='\u{f8ff}').contains(c);
    if typed.chars().last().is_some_and(|c| nothing(&c)) {
        return -2; // an arrow after some letters moves on its own
    }
    let typed: Vec<char> = typed.chars().filter(|c| !nothing(c)).collect();
    let Some(first) = typed.first() else {
        return -1;
    };
    let again = typed.iter().all(|c| c == first);
    let what: String = typed[..if again { 1 } else { typed.len() }]
        .iter()
        .collect();
    let what = what.to_lowercase();
    let from = at.max(0) as usize + again as usize;
    let starts = |i: &usize| {
        let text = texts[*i].as_ref().to_lowercase();
        text.starts_with(&what) || text.rsplit('/').next().unwrap().starts_with(&what)
    };
    let mut round = (0..texts.len()).map(|i| (from + i) % texts.len());
    round.find(starts).map_or(-1, |i| i as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_goes_to_the_next_one_that_starts_so() {
        let folders = ["/ (top folder)", "/Books", "/Books/Maps", "/Music", ""];
        // repeating it selects each one in turn, back to the first
        assert_eq!([0, 2, 3].map(|at| seek(&folders, "m", at)), [2, 3, 2]);
        assert_eq!(seek(&folders, "mm", 2), 3);
        // more letters stay on the current item while it still matches
        assert_eq!([seek(&folders, "mu", 3), seek(&folders, "/bo", 0)], [3, 1]);
        // Shift, an arrow or a letter that starts no item changes nothing
        assert_eq!(
            ["\u{10}", "\u{f701}", "z", ""].map(|k| seek(&folders, k, 1)),
            [-2, -2, -1, -1]
        );
        assert_eq!(seek(&folders, "m\u{f729}", 0), -2);
        assert_eq!(seek(&["64 KB", "128 KB"], "\u{10}1", 0), 1);
        assert_eq!(seek::<&str>(&[], "a", 0), -1);
    }

    /// What Intl.NumberFormat wrote in the previous app, value by value.
    #[test]
    fn numbers_are_written_as_each_language_does() {
        let same = |what: [String; 9], want: [&str; 9]| assert_eq!(what, want);
        let all = || {
            [
                num(1234.0),
                num(12345.0),
                bytes(999.0),
                bytes(1250.0), // halves round up
                bytes(99_950_000.0),
                bytes(64e9),
                block_size(1536.0),
                percent(0.07),
                percent(0.12345),
            ]
        };
        let es = [
            "1234",
            "12.345",
            "999 B",
            "1,3 KB",
            "100 MB",
            "64,0 GB",
            "1,5 KB",
            "7\u{a0}%",
            "12,3\u{a0}%",
        ];
        same(all(), es);
        // the percentage keeps its width from 1,9 % to 2 %
        let run = [0.0, 0.02, 0.1].map(running_percent);
        assert_eq!(run, ["0\u{a0}%", "2,0\u{a0}%", "10\u{a0}%"]);
        set_lang(Lang::En);
        let en = [
            "1,234", "12,345", "999 B", "1.3 KB", "100 MB", "64.0 GB", "1.5 KB", "7%", "12.3%",
        ];
        same(all(), en);
    }

    #[test]
    fn times_are_told_exactly_when_over_and_roughly_when_not() {
        assert_eq!([duration(188.9), duration(3723.0)], ["3:08", "1:02:03"]);
        let left = [1.0, 56.0, 718.0, 3590.0, 4800.0].map(roughly);
        assert_eq!(left, ["5 s", "1 min", "12 min", "1 h", "1 h 20 min"]);
    }

    fn holes(s: &str) -> Vec<&str> {
        let mut all: Vec<_> = s.split('{').skip(1).map(|p| &p[..1]).collect();
        all.sort();
        all
    }

    #[test]
    fn both_languages_say_the_same_things() {
        for (i, (key, es, en)) in TEXTS.iter().enumerate() {
            assert!(!es.is_empty() && !en.is_empty(), "{key}");
            assert_eq!(holes(es), holes(en), "{key}");
            assert!(TEXTS[..i].iter().all(|t| t.0 != *key), "{key} twice");
        }
        for (key, es, en) in WINDOWS {
            let other = TEXTS.iter().find(|t| t.0 == *key).expect(key);
            let same = holes(es) == holes(other.1) && holes(en) == holes(other.1);
            assert!(same, "{key}");
        }
    }

    /// A missing key would be shown as it is, and the compiler does not detect
    /// it.
    #[test]
    fn every_text_that_the_screens_and_the_code_ask_for_is_there() {
        fn files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                match p.is_dir() {
                    true => files(&p, out),
                    false => out.push(p),
                }
            }
        }
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut all = vec![];
        files(&here.join("src"), &mut all);
        files(&here.join("ui"), &mut all);
        // the possible first parts of a key: "drives", "err"…
        let areas: Vec<_> = TEXTS.iter().map(|t| t.0.split('.').next()).collect();
        let is_key = |s: &str| {
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '_';
            let area = s.split_once('.').filter(|(_, rest)| !rest.is_empty());
            s.chars().all(plain) && area.is_some_and(|(a, _)| areas.contains(&Some(a)))
        };
        let mut n = 0;
        for f in all.iter().filter(|f| !f.ends_with("i18n.rs")) {
            let Ok(text) = std::fs::read_to_string(f) else {
                continue;
            };
            // keys used by name, even if no text is left with that first part
            for call in ["Fmt.t(", " t(", "(t("] {
                let asked = text.split(call).skip(1).filter_map(|s| s.strip_prefix('"'));
                for key in asked.filter_map(|s| s.split('"').next()) {
                    let known = TEXTS.iter().any(|t| t.0 == key);
                    assert!(known, "{key} in {}", f.display());
                }
            }
            let imported = |s: &str| s.ends_with(".slint");
            for key in text.split('"').filter(|s| is_key(s) && !imported(s)) {
                n += 1;
                let known = TEXTS.iter().any(|t| t.0 == key)
                    || key.starts_with("fsck.") && key.ends_with("fat");
                assert!(known, "{key} in {}", f.display());
            }
        }
        assert!(n > 200, "only {n} keys were found");
    }
}
