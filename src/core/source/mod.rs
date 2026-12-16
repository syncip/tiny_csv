//! Andere Dateitypen: gepackte CSV, Excel, Parquet, MATLAB, HDF5 und Binärdateien.
//!
//! Alles wird beim Öffnen in eine Tabelle aus Text übersetzt. So arbeiten Tabelle, Diagramm, Formeln und
//! Export ohne Sonderfälle. Die ursprüngliche Datei wird nur gelesen und nie überschrieben.

pub mod binary;
mod excel;
mod hdf;
mod mat;
mod parquet;
pub mod table;

use super::detect::{self, DELIMS};
use super::doc::{Document, LOAD_LIMIT, Shape};
use super::job::Progress;
use super::view::Data;
use binary::Layout;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

pub const CANCELLED: &str = "Abgebrochen";
/// Endungen im Öffnen-Dialog
pub const TEXT_EXT: [&str; 6] = ["csv", "tsv", "txt", "dat", "asc", "log"];
pub const OTHER_EXT: [&str; 15] =
    ["gz", "zst", "zip", "xlsx", "xlsm", "xlsb", "xls", "ods", "parquet", "mat", "h5", "hdf5", "bin", "raw", "bdf"];

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Kind {
    Text,
    Gzip,
    Zstd,
    Zip,
    Excel,
    Parquet,
    Mat,
    Hdf,
    Binary,
}

/// Was in einer Datei steckt: Tabellenblatt, Datei im Archiv oder Variable
#[derive(Clone, PartialEq, Debug)]
pub struct Part {
    pub name: String,
    pub info: String,
    /// Zeilenzahl; Variablen gleicher Länge kommen in eine Tabelle.
    pub rows: u64,
    /// Warum sich der Teil nicht lesen lässt
    pub problem: Option<String>,
}

/// Woher der Inhalt eines Dokuments stammt
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Origin {
    Part { kind: Kind, parts: Vec<String>, label: bool },
    Binary(Layout),
}

pub enum Probe {
    /// Gewöhnliche Textdatei
    Text,
    Ready(Origin),
    Choose(Kind, Vec<Part>),
    /// Binärdatei, deren Aufbau niemand kennt
    Layout,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Erkennt den Dateityp am Inhalt, nicht an der Endung.
pub fn sniff(path: &Path) -> io::Result<Kind> {
    let mut head = vec![];
    File::open(path)?.take(64 << 10).read_to_end(&mut head)?;
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let starts = |m: &[u8]| head.starts_with(m);
    Ok(if starts(&[0x1F, 0x8B]) {
        Kind::Gzip
    } else if starts(&[0x28, 0xB5, 0x2F, 0xFD]) {
        Kind::Zstd
    } else if starts(b"PK\x03\x04") {
        if office(path) { Kind::Excel } else { Kind::Zip }
    } else if starts(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        Kind::Excel
    } else if starts(b"PAR1") {
        Kind::Parquet
    } else if hdf::is(&head) {
        Kind::Hdf
    } else if mat::is(&head, ext == "mat") {
        Kind::Mat
    } else if looks_binary(&head) {
        Kind::Binary
    } else {
        Kind::Text
    })
}

/// Tabellenmappen sind ZIP-Archive mit festen Einträgen.
fn office(path: &Path) -> bool {
    let Ok(z) = File::open(path).map_err(err).and_then(|f| zip::ZipArchive::new(BufReader::new(f)).map_err(err)) else { return false };
    z.file_names().any(|n| n == "xl/workbook.xml" || n == "xl/workbook.bin" || n == "content.xml")
}

/// Steuerzeichen kommen in Messdaten als Text nicht vor.
fn looks_binary(head: &[u8]) -> bool {
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    let odd = head.iter().filter(|b| matches!(b, 1..=8 | 14..=25 | 28..=31 | 127)).count();
    head.contains(&0) || odd * 100 > head.len()
}

/// Sieht nach, was in der Datei steckt, ohne die Daten zu lesen.
pub fn probe(path: &Path, p: &Progress) -> Result<Probe, String> {
    let kind = sniff(path).map_err(err)?;
    let parts = match kind {
        Kind::Text => return Ok(Probe::Text),
        Kind::Binary => return Ok(Probe::Layout),
        Kind::Gzip | Kind::Zstd | Kind::Parquet => return Ok(Probe::Ready(Origin::Part { kind, parts: vec![], label: false })),
        Kind::Zip => entries(path)?,
        Kind::Excel => excel::sheets(path)?,
        Kind::Mat => table::parts(&mat::read(path, None, p)?),
        Kind::Hdf => table::parts(&hdf::read(path, None, p)?),
    };
    let mut good = parts.iter().filter(|p| p.problem.is_none());
    match (good.next(), good.next()) {
        (Some(a), None) if parts.len() == 1 => Ok(Probe::Ready(Origin::Part { kind, parts: vec![a.name.clone()], label: false })),
        (None, _) => Err(parts.first().and_then(|p| Some(format!("„{}“: {}", p.name, p.problem.as_ref()?))).unwrap_or("Die Datei enthält keine Daten.".into())),
        _ => Ok(Probe::Choose(kind, parts)),
    }
}

/// Verteilt eine Auswahl auf Dokumente. Nur Variablen gleicher Länge passen in eine Tabelle.
pub fn arrange(kind: Kind, parts: &[Part], apart: bool) -> Vec<Origin> {
    let mut groups: Vec<(u64, Vec<String>)> = vec![];
    for p in parts {
        match groups.iter_mut().find(|g| !apart && matches!(kind, Kind::Mat | Kind::Hdf) && g.0 == p.rows) {
            Some(g) => g.1.push(p.name.clone()),
            None => groups.push((p.rows, vec![p.name.clone()])),
        }
    }
    groups.into_iter().map(|(_, parts)| Origin::Part { kind, parts, label: true }).collect()
}

pub fn open(path: &Path, origin: &Origin, p: &Progress) -> Result<Document, String> {
    open_with(path, origin, LOAD_LIMIT, p)
}

pub fn open_with(path: &Path, origin: &Origin, limit: u64, p: &Progress) -> Result<Document, String> {
    let mut sink = Sink::new(limit);
    let mut notes = vec![];
    let shape = match origin {
        Origin::Binary(l) => {
            let f = File::open(path).map_err(err)?;
            // SAFETY: Die Datei wird nur gelesen, und Windows verhindert das Kürzen einer abgebildeten Datei.
            let m = unsafe { memmap2::Mmap::map(&f) }.map_err(err)?;
            l.write(&m, &mut sink, p)?
        }
        Origin::Part { kind, parts, .. } => {
            let one = || parts.first().ok_or("Es ist nichts ausgewählt.");
            match kind {
                Kind::Gzip | Kind::Zstd => {
                    let f = File::open(path).map_err(err)?;
                    p.total.store(f.metadata().map_or(0, |m| m.len()), Relaxed);
                    let r = Counted { r: BufReader::with_capacity(1 << 20, f), p };
                    if *kind == Kind::Gzip {
                        pour(flate2::bufread::MultiGzDecoder::new(BufReader::with_capacity(1 << 20, r)), &mut sink, p)?;
                    } else {
                        pour(zstd::Decoder::new(r).map_err(err)?, &mut sink, p)?;
                    }
                    Shape::Detect(None)
                }
                Kind::Zip => {
                    let f = BufReader::new(File::open(path).map_err(err)?);
                    let mut z = zip::ZipArchive::new(f).map_err(err)?;
                    let e = z.by_name(one()?).map_err(err)?;
                    p.total.store(e.size(), Relaxed);
                    pour(Counted { r: e, p }, &mut sink, p)?;
                    Shape::Detect(None)
                }
                Kind::Excel => excel::write(path, one()?, &mut sink, p)?,
                Kind::Parquet => parquet::write(path, &mut sink, &mut notes, p)?,
                Kind::Mat => table::write(mat::read(path, Some(parts), p)?, parts, &mut sink, p)?,
                Kind::Hdf => table::write(hdf::read(path, Some(parts), p)?, parts, &mut sink, p)?,
                Kind::Text | Kind::Binary => return Err("Der Aufbau der Datei ist nicht bekannt.".into()),
            }
        }
    };
    let size = sink.len;
    let mut data = sink.finish().map_err(err)?;
    if matches!(shape, Shape::Detect(None)) {
        if let Data::Owned(v) = data {
            data = Data::Owned(super::doc::to_utf8(v));
        }
        if looks_binary(&data[..data.len().min(64 << 10)]) {
            return Err("Gepackt ist keine Textdatei. Entpacke sie und öffne sie dann selbst.".into());
        }
    }
    if data.is_empty() {
        return Err("Die Datei enthält keine Daten.".into());
    }
    let mut d = Document::from_data(path, data, size, shape);
    if let Origin::Part { parts, label: true, .. } = origin {
        let rest = if parts.len() > 3 { " …" } else { "" };
        d.name = format!("{} · {}{rest}", d.name, parts[..parts.len().min(3)].join(", "));
    }
    (d.origin, d.notes) = (Some(origin.clone()), notes);
    Ok(d)
}

fn entries(path: &Path) -> Result<Vec<Part>, String> {
    let mut z = zip::ZipArchive::new(BufReader::new(File::open(path).map_err(err)?)).map_err(err)?;
    let mut out = vec![];
    for i in 0..z.len() {
        let e = z.by_index_raw(i).map_err(err)?;
        if e.is_dir() || e.name().starts_with("__MACOSX/") {
            continue;
        }
        let problem = if e.encrypted() {
            Some("Mit Passwort verschlüsselt".to_owned())
        } else {
            let ext = e.name().rsplit('.').next().unwrap_or("").to_lowercase();
            OTHER_EXT.contains(&ext.as_str()).then(|| "Erst entpacken, dann öffnen".to_owned())
        };
        out.push(Part { name: e.name().to_owned(), info: size_text(e.size()), rows: i as u64, problem });
    }
    Ok(out)
}

pub fn size_text(b: u64) -> String {
    let (v, u) = match b {
        0..1_000 => return format!("{b} Byte"),
        1_000..1_000_000 => (b as f64 / 1e3, "kB"),
        1_000_000..1_000_000_000 => (b as f64 / 1e6, "MB"),
        _ => (b as f64 / 1e9, "GB"),
    };
    format!("{v:.1} {u}").replace('.', ",")
}

/// Meldet gelesene Bytes als Fortschritt.
struct Counted<'a, R> {
    r: R,
    p: &'a Progress,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.r.read(b)?;
        self.p.add(n as u64);
        Ok(n)
    }
}

impl<R: io::BufRead> io::BufRead for Counted<'_, R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.r.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        self.p.add(n as u64);
        self.r.consume(n);
    }
}

fn pour(mut r: impl Read, sink: &mut Sink, p: &Progress) -> Result<(), String> {
    let mut buf = vec![0; 1 << 20];
    loop {
        if p.cancelled() {
            return Err(CANCELLED.into());
        }
        let n = r.read(&mut buf).map_err(|e| format!("Entpacken fehlgeschlagen: {e}"))?;
        if n == 0 {
            return Ok(());
        }
        sink.write_all(&buf[..n]).map_err(err)?;
    }
}

/// Nimmt die Tabelle auf: klein im Arbeitsspeicher, groß in einer Datei, die sich beim Schließen selbst löscht.
pub struct Sink {
    buf: Vec<u8>,
    file: Option<BufWriter<File>>,
    limit: u64,
    len: u64,
}

impl Sink {
    pub fn new(limit: u64) -> Self {
        Self { buf: vec![], file: None, limit, len: 0 }
    }

    fn finish(self) -> io::Result<Data> {
        let Some(w) = self.file else { return Ok(Data::Owned(self.buf)) };
        let f = w.into_inner().map_err(|e| e.into_error())?;
        // SAFETY: Die Datei hat keinen Namen, den andere kennen, und wird nicht mehr verändert.
        Ok(Data::Temp(unsafe { memmap2::Mmap::map(&f)? }, f))
    }
}

impl Write for Sink {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.len += b.len() as u64;
        if self.file.is_none() && self.len > self.limit {
            let mut w = BufWriter::with_capacity(1 << 20, tempfile::tempfile()?);
            w.write_all(&std::mem::take(&mut self.buf))?;
            self.file = Some(w);
        }
        match &mut self.file {
            Some(f) => f.write_all(b)?,
            None => self.buf.extend_from_slice(b),
        }
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.as_mut().map_or(Ok(()), |f| f.flush())
    }
}

/// Übersetzte Tabellen trennen mit Semikolon und schreiben Dezimalkomma, wie es Excel hier erwartet.
pub const DELIM: u8 = DELIMS[0];
pub const DECIMAL: u8 = b',';

pub(super) fn fixed(columns: usize) -> Shape {
    Shape::Known(detect::Detected {
        columns,
        format: detect::Format {
            enc: detect::Enc::Utf8,
            bom: false,
            delim: DELIM,
            decimal: DECIMAL,
            quoted_newlines: false,
            crlf: false,
            header_row: Some(0),
            unit_row: None,
            data_start: 1,
        },
    })
}
