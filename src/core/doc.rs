//! Geöffnete Datei mit Bearbeitung und Rückgängig-Verlauf.

use super::detect::{self, Enc, Format, Kind};
use super::job::{Job, Progress};
use super::parse::split_offsets;
use super::view::{ColSrc, Data, Edit, Piece, RowMap, RowSrc, Rule, View, VirtCol, quotes_balanced};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Bis zu dieser Größe wird die Datei komplett geladen. Das hält sie nicht gesperrt und
/// ist unempfindlich gegen abreißende Netzlaufwerke.
pub const LOAD_LIMIT: u64 = 256 << 20;

#[derive(Clone)]
struct Structure {
    fmt: Format,
    rows: Option<Arc<RowMap>>,
    cols: Option<Arc<Vec<ColSrc>>>,
    cols_base: usize,
    virt: Arc<Vec<Arc<VirtCol>>>,
    rules: Arc<Vec<Rule>>,
}

enum Undo {
    Cells(Vec<(RowSrc, ColSrc, Option<Edit>)>),
    Structure(Box<Structure>),
}

pub struct Document {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub view: View,
    /// Ändert sich mit jeder Bearbeitung; Diagramme erkennen daran veraltete Daten.
    pub revision: u64,
    pub index_job: Option<Job<()>>,
    saved_revision: u64,
    undo: Vec<(u64, Undo)>,
    redo: Vec<(u64, Undo)>,
    new_rows: u32,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Revisionen sind programmweit eindeutig, damit Rückgängig alte Stände sicher wiedererkennt.
fn next_revision() -> u64 {
    static R: AtomicU64 = AtomicU64::new(1);
    R.fetch_add(1, Relaxed)
}

fn decode_utf16(b: &[u8], le: bool) -> Vec<u8> {
    let units = b.chunks_exact(2).map(|c| {
        if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }
    });
    char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect::<String>()
        .into_bytes()
}

fn load(path: &Path, limit: u64) -> io::Result<(Data, u64)> {
    let mut f = File::open(path)?;
    let size = f.metadata()?.len();
    if size > limit {
        // SAFETY: Die Datei wird nur gelesen. Windows verhindert das Kürzen einer
        // abgebildeten Datei, sodass der Bereich gültig bleibt.
        return Ok((Data::Map(unsafe { memmap2::Mmap::map(&f)? }), size));
    }
    let mut v = Vec::with_capacity(size as usize + 1);
    f.read_to_end(&mut v)?;
    match v.get(..2) {
        Some([0xFF, 0xFE]) => v = decode_utf16(&v[2..], true),
        Some([0xFE, 0xFF]) => v = decode_utf16(&v[2..], false),
        _ => {}
    }
    Ok((Data::Owned(v), size))
}

impl Document {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_with(path, LOAD_LIMIT)
    }

    pub fn open_with(path: &Path, limit: u64) -> io::Result<Self> {
        let (data, size) = load(path, limit)?;
        let bom = if data.starts_with(&[0xEF, 0xBB, 0xBF]) { 3 } else { 0 };
        let body = &data[bom..];
        let head = &body[..body.len().min(4 << 20)];
        let mid = body.len() / 2;
        let middle = if body.len() > 8 << 20 { &body[mid..(mid + (2 << 20)).min(body.len())] } else { &[][..] };
        let mut det = detect::detect(head, middle, head.len() == body.len());
        det.format.bom = bom > 0;
        let m = middle.iter().position(|&b| b == b'\n').map_or(&[][..], |p| &middle[p..]);
        let ansi = bom == 0 && [head, m].iter().any(|s| detect::detect_encoding(s) == Enc::Cp1252);
        det.format.enc = if ansi { Enc::Cp1252 } else { Enc::Utf8 };
        if det.format.quoted_newlines {
            det.format.quoted_newlines = if size <= LOAD_LIMIT {
                quotes_balanced(&data)
            } else {
                head.split(|&b| b == b'\n').any(|l| l.iter().filter(|&&b| b == b'"').count() % 2 == 1)
            };
        }
        let revision = next_revision();
        let mut doc = Self {
            id: NEXT_ID.fetch_add(1, Relaxed),
            path: path.to_owned(),
            name: path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            size,
            view: View::new(Arc::new(data), det.format, det.columns),
            revision,
            index_job: None,
            saved_revision: revision,
            undo: vec![],
            redo: vec![],
            new_rows: 0,
        };
        doc.start_index();
        Ok(doc)
    }

    fn start_index(&mut self) {
        let (data, index) = (self.view.data.clone(), self.view.index.clone());
        let start = if self.view.fmt.bom { 3 } else { 0 };
        let quoted = self.view.fmt.quoted_newlines;
        self.index_job = Some(Job::spawn("Zeilen indizieren", move |p: &Progress| index.build(&data, start, quoted, p)));
    }

    pub fn wait_index(&mut self) {
        if let Some(j) = self.index_job.take() {
            j.wait();
        }
    }

    pub fn ready(&self) -> bool {
        self.view.index.is_done()
    }

    pub fn dirty(&self) -> bool {
        self.revision != self.saved_revision
    }

    /// Neue Einleseeinstellungen. Ändert sich die Zerlegung, gehen Änderungen verloren.
    pub fn set_format(&mut self, fmt: Format) {
        let old = &self.view.fmt;
        if fmt.delim != old.delim || fmt.quoted_newlines != old.quoted_newlines {
            let width = self
                .view
                .data
                .split(|&b| b == b'\n')
                .take(500)
                .map(|l| split_offsets(l, fmt.delim).len() - 1)
                .max()
                .unwrap_or(1);
            self.index_job = None;
            self.view = View::new(self.view.data.clone(), fmt, width);
            self.undo.clear();
            self.redo.clear();
            self.start_index();
            self.revision = next_revision();
            self.saved_revision = self.revision;
        } else {
            let clean = !self.dirty();
            self.view.fmt = fmt;
            self.revision = next_revision();
            if clean {
                self.saved_revision = self.revision;
            }
        }
    }

    /// Legt Spaltentypen fest; `None` stellt die automatische Erkennung wieder her.
    pub fn set_types(&mut self, types: impl IntoIterator<Item = (ColSrc, Option<Kind>)>) {
        let map = Arc::make_mut(&mut self.view.types);
        for (c, k) in types {
            match k {
                Some(k) => map.insert(c, k),
                None => map.remove(&c),
            };
        }
        let clean = !self.dirty();
        self.revision = next_revision();
        if clean {
            self.saved_revision = self.revision;
        }
    }

    fn structure(&self) -> Structure {
        let v = &self.view;
        Structure {
            fmt: v.fmt.clone(),
            rows: v.rows.clone(),
            cols: v.cols.clone(),
            cols_base: v.cols_base,
            virt: v.virt.clone(),
            rules: v.rules.clone(),
        }
    }

    fn push(&mut self, u: Undo) {
        self.undo.push((self.revision, u));
        self.redo.clear();
        self.revision = next_revision();
    }

    /// Wendet einen Schritt an und liefert seine Umkehrung.
    fn swap(&mut self, u: Undo) -> Undo {
        match u {
            Undo::Cells(list) => {
                let edits = Arc::make_mut(&mut self.view.edits);
                let mut inv = Vec::with_capacity(list.len());
                // Rückwärts, damit mehrfach geänderte Zellen den ältesten Stand erhalten.
                for (r, c, e) in list.into_iter().rev() {
                    let row = edits.entry(r).or_default();
                    let old = match e {
                        Some(e) => row.insert(c, e),
                        None => row.remove(&c),
                    };
                    if row.is_empty() {
                        edits.remove(&r);
                    }
                    inv.push((r, c, old));
                }
                Undo::Cells(inv)
            }
            Undo::Structure(s) => {
                let old = self.structure();
                let v = &mut self.view;
                v.fmt = s.fmt;
                v.rows = s.rows;
                v.cols = s.cols;
                v.cols_base = s.cols_base;
                v.virt = s.virt;
                v.rules = s.rules;
                Undo::Structure(Box::new(old))
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        if let Some((rev, u)) = self.undo.pop() {
            let inv = self.swap(u);
            self.redo.push((self.revision, inv));
            self.revision = rev;
        }
    }

    pub fn redo(&mut self) {
        if let Some((rev, u)) = self.redo.pop() {
            let inv = self.swap(u);
            self.undo.push((self.revision, inv));
            self.revision = rev;
        }
    }

    pub fn set_cells(&mut self, cells: impl IntoIterator<Item = (u64, usize, String)>) {
        let seq = self.view.rules.len() as u32;
        let mut list = vec![];
        for (row, col, text) in cells {
            let Some(src) = self.view.row_src(row) else { continue };
            if self.view.cols.is_none() {
                self.view.width.fetch_max(col + 1, Relaxed);
            } else if col >= self.view.n_cols() {
                continue;
            }
            if self.view.cell(row, col) != text {
                list.push((src, self.view.cell_col(row, col), Some(Edit { text, seq })));
            }
        }
        if list.is_empty() {
            return;
        }
        list.reverse(); // swap() arbeitet rückwärts
        let inv = self.swap(Undo::Cells(list));
        self.push(inv);
    }

    fn change(&mut self, f: impl FnOnce(&mut Self)) {
        let before = self.structure();
        f(self);
        self.push(Undo::Structure(Box::new(before)));
    }

    fn row_map(&self) -> RowMap {
        self.view.rows.as_ref().map_or_else(
            || RowMap::new(vec![Piece { start: 0, len: self.view.index.rows(), new: false }]),
            |m| (**m).clone(),
        )
    }

    /// Strukturänderungen setzen einen fertigen Zeilenindex voraus.
    pub fn insert_rows(&mut self, at: u64, count: u32) {
        if !self.ready() || count == 0 {
            return;
        }
        self.change(|d| {
            let piece = Piece { start: d.new_rows as u64, len: count as u64, new: true };
            d.new_rows += count;
            d.view.rows = Some(Arc::new(d.row_map().splice(at.min(d.view.n_rows()), 0, Some(piece))));
            let n = count as u64;
            let f = &mut d.view.fmt;
            for m in [&mut f.header_row, &mut f.unit_row].into_iter().flatten() {
                if at <= *m {
                    *m += n;
                }
            }
            if at < f.data_start {
                f.data_start += n;
            }
        });
    }

    pub fn delete_rows(&mut self, at: u64, count: u64) {
        let count = count.min(self.view.n_rows().saturating_sub(at));
        if !self.ready() || count == 0 {
            return;
        }
        self.change(|d| {
            d.view.rows = Some(Arc::new(d.row_map().splice(at, count, None)));
            let end = at + count;
            let f = &mut d.view.fmt;
            for m in [&mut f.header_row, &mut f.unit_row] {
                *m = match *m {
                    Some(r) if r >= end => Some(r - count),
                    Some(r) if r >= at => None,
                    r => r,
                };
            }
            if f.data_start >= end {
                f.data_start -= count;
            } else if f.data_start > at {
                f.data_start = at;
            }
        });
    }

    fn col_list(&mut self) -> Vec<ColSrc> {
        if let Some(c) = &self.view.cols {
            return (**c).clone();
        }
        let w = self.view.width.load(Relaxed);
        self.view.cols_base = w;
        (0..w as u32).map(ColSrc::Orig).collect()
    }

    pub fn delete_cols(&mut self, cols: std::ops::Range<usize>) {
        self.change(|d| {
            let mut l = d.col_list();
            let end = cols.end.min(l.len());
            l.drain(cols.start.min(end)..end);
            d.view.cols = Some(Arc::new(l));
        });
    }

    /// Fügt eine Spalte ein (`replace`: ersetzt die Spalte an `at`). `vals` folgt den Datenzeilen.
    pub fn put_column(&mut self, at: usize, replace: bool, name: &str, unit: &str, vals: Option<&[f64]>) {
        if !self.ready() {
            return;
        }
        let mut col = VirtCol { name: name.into(), unit: unit.into(), ..Default::default() };
        if let Some(vals) = vals {
            let start = self.view.fmt.data_start;
            let pieces = self.view.pieces(start..self.view.n_rows().max(start));
            let orig = || pieces.iter().filter(|p| !p.1.new);
            col.first = orig().map(|p| p.1.start).min().unwrap_or(0);
            let end = orig().map(|p| p.1.start + p.1.len).max().unwrap_or(0);
            col.vals = vec![f64::NAN; (end - col.first) as usize];
            for (log, p) in &pieces {
                let a = ((log - start) as usize).min(vals.len());
                let b = ((log - start + p.len) as usize).min(vals.len());
                let v = &vals[a..b];
                if p.new {
                    col.new_vals.extend(v.iter().enumerate().map(|(i, &x)| ((p.start + i as u64) as u32, x)));
                } else {
                    let o = (p.start - col.first) as usize;
                    col.vals[o..o + v.len()].copy_from_slice(v);
                }
            }
        }
        self.change(|d| {
            let mut l = d.col_list();
            let src = ColSrc::Virt(d.view.virt.len() as u32);
            Arc::make_mut(&mut d.view.virt).push(Arc::new(col));
            if replace && at < l.len() {
                l[at] = src;
            } else {
                l.insert(at.min(l.len()), src);
            }
            d.view.cols = Some(Arc::new(l));
        });
    }

    /// Ersetzen über die ganze Datei. Die Regel wirkt beim Lesen und kostet sofort nichts.
    pub fn add_rule(&mut self, rule: Rule) {
        self.change(|d| Arc::make_mut(&mut d.view.rules).push(rule));
    }
}
