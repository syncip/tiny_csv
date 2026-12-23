//! Geöffnete Datei mit Bearbeitung und Rückgängig-Verlauf.

use super::calc::{self, Calc, Names, Outcome, Results, Target, Tok};
use super::detect::{self, Enc, Format};
use super::job::{Job, Progress};
use super::source::{self, Origin};
use super::view::{ColSrc, ColType, Data, Edit, Edits, Invalid, InvalidMap, Piece, RowMap, RowSrc, Rule, View, VirtCol, quotes_balanced};
use std::collections::{HashMap, HashSet};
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
    edits: Arc<Edits>,
    calcs: Arc<Vec<Calc>>,
}

enum Undo {
    Cells(Vec<(RowSrc, ColSrc, Option<Edit>)>, Arc<Vec<Calc>>),
    Structure(Box<Structure>),
}

pub struct Document {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    /// Aus einem anderen Dateityp übersetzt; die Datei unter `path` ist dann kein Text.
    pub origin: Option<Origin>,
    /// Was beim Übersetzen nicht mitkam
    pub notes: Vec<String>,
    pub view: View,
    /// Ursprünglich erkannte Einleseeinstellungen
    pub detected: Format,
    /// Bearbeitungsstand; Rückgängig stellt den alten wieder her.
    pub revision: u64,
    /// Ändert sich mit jedem neuen Inhalt, auch durch Formeln. Diagramme erkennen daran veraltete Daten.
    pub stamp: u64,
    /// Stand, für den die Formeln gerechnet sind
    calc_for: u64,
    calc_errors: HashMap<Target, String>,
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
    let units = b.as_chunks::<2>().0.iter().map(|c| {
        if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }
    });
    char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect::<String>()
        .into_bytes()
}

/// Wandelt UTF-16 mit Kennung um, alles andere bleibt.
pub(super) fn to_utf8(v: Vec<u8>) -> Vec<u8> {
    match v.get(..2) {
        Some([0xFF, 0xFE]) => decode_utf16(&v[2..], true),
        Some([0xFE, 0xFF]) => decode_utf16(&v[2..], false),
        _ => v,
    }
}

/// Was über die Tabelle schon bekannt ist
pub enum Shape {
    /// Trennzeichen und Dezimaltrenner, falls bekannt
    Detect(Option<(u8, u8)>),
    Known(detect::Detected),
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
    Ok((Data::Owned(to_utf8(v)), size))
}

/// So viele Zellen erhalten beim Ausfüllen je eine eigene Formel.
const CELLS_MAX: u64 = 5000;

impl Document {
    /// Neue Tabelle aus einer Auswertung. Sie gilt als ungespeichert; `near` gibt den Ordner zum Speichern vor.
    pub fn from_text(near: &Path, name: &str, text: String) -> Self {
        let size = text.len() as u64;
        let path = near.parent().unwrap_or(Path::new("")).join(name);
        let mut d = Self::from_data(&path, Data::Owned(text.into_bytes()), size, Shape::Detect(Some((b';', b','))));
        d.origin = Some(Origin::Part { kind: source::Kind::Text, parts: vec![], label: false });
        d.saved_revision = 0;
        d
    }

    /// Ergebnis einer Auswertung statt einer Datei
    pub fn made(&self) -> bool {
        matches!(self.origin, Some(Origin::Part { kind: source::Kind::Text, .. }))
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_with(path, LOAD_LIMIT)
    }

    pub fn open_with(path: &Path, limit: u64) -> io::Result<Self> {
        let (data, size) = load(path, limit)?;
        Ok(Self::from_data(path, data, size, Shape::Detect(None)))
    }

    pub(super) fn from_data(path: &Path, data: Data, size: u64, shape: Shape) -> Self {
        let det = match shape {
            Shape::Known(d) => d,
            Shape::Detect(known) => Self::examine(&data, size, known),
        };
        let revision = next_revision();
        let mut doc = Self {
            id: NEXT_ID.fetch_add(1, Relaxed),
            path: path.to_owned(),
            name: path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            size,
            origin: None,
            notes: vec![],
            detected: det.format.clone(),
            view: View::new(Arc::new(data), det.format, det.columns),
            revision,
            stamp: revision,
            calc_for: 0,
            calc_errors: HashMap::new(),
            index_job: None,
            saved_revision: revision,
            undo: vec![],
            redo: vec![],
            new_rows: 0,
        };
        doc.start_index();
        doc
    }

    fn examine(data: &Data, size: u64, known: Option<(u8, u8)>) -> detect::Detected {
        let bom = if data.starts_with(&[0xEF, 0xBB, 0xBF]) { 3 } else { 0 };
        let body = &data[bom..];
        let head = &body[..body.len().min(4 << 20)];
        let mid = body.len() / 2;
        let middle = if body.len() > 8 << 20 { &body[mid..(mid + (2 << 20)).min(body.len())] } else { &[][..] };
        let mut det = detect::detect_as(head, middle, head.len() == body.len(), known);
        det.format.bom = bom > 0;
        let m = middle.iter().position(|&b| b == b'\n').map_or(&[][..], |p| &middle[p..]);
        let ansi = bom == 0 && [head, m].iter().any(|s| detect::detect_encoding(s) == Enc::Cp1252);
        det.format.enc = if ansi { Enc::Cp1252 } else { Enc::Utf8 };
        if det.format.quoted_newlines {
            det.format.quoted_newlines = if size <= LOAD_LIMIT {
                quotes_balanced(data)
            } else {
                head.split(|&b| b == b'\n').any(|l| l.iter().filter(|&&b| b == b'"').count() % 2 == 1)
            };
        }
        det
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
            let width = View::measure(&self.view.data, fmt.delim);
            self.index_job = None;
            self.view = View::new(self.view.data.clone(), fmt, width);
            self.undo.clear();
            self.redo.clear();
            self.start_index();
            self.set_revision(next_revision());
            self.saved_revision = self.revision;
        } else {
            let clean = !self.dirty();
            self.view.fmt = fmt;
            self.set_revision(next_revision());
            if clean {
                self.saved_revision = self.revision;
            }
        }
    }

    /// Der Stand `rev` steht jetzt auch auf der Platte.
    pub fn mark_saved(&mut self, rev: u64) {
        self.saved_revision = rev;
    }

    /// Legt Spaltentypen fest; `None` stellt die automatische Erkennung wieder her.
    pub fn set_types(&mut self, types: impl IntoIterator<Item = (ColSrc, Option<ColType>)>) {
        let map = Arc::make_mut(&mut self.view.types);
        for (c, k) in types {
            match k {
                Some(k) => map.insert(c, k),
                None => map.remove(&c),
            };
        }
        let clean = !self.dirty();
        self.set_revision(next_revision());
        if clean {
            self.saved_revision = self.revision;
        }
    }

    /// Legt die Einheiten von Spalten neu fest. Sie gelten nur für die Anzeige, die Datei bleibt unverändert.
    pub fn set_units(&mut self, units: impl IntoIterator<Item = (ColSrc, String)>) {
        self.view.units = Arc::new(units.into_iter().collect());
    }

    /// Legt fest, welche Zahlen als ungültig gelten. Die Datei bleibt unverändert, alle Rechnungen folgen.
    pub fn set_invalid(&mut self, list: impl IntoIterator<Item = (Invalid, Vec<ColSrc>)>) {
        let map = InvalidMap::new(list);
        if map == *self.view.invalid {
            return;
        }
        self.view.invalid = Arc::new(map);
        let clean = !self.dirty();
        self.set_revision(next_revision());
        if clean {
            self.saved_revision = self.revision;
        }
    }

    fn set_revision(&mut self, r: u64) {
        self.revision = r;
        self.stamp = next_revision();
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
            edits: v.edits.clone(),
            calcs: v.calcs.clone(),
        }
    }

    fn push(&mut self, u: Undo) {
        self.undo.push((self.revision, u));
        self.redo.clear();
        self.set_revision(next_revision());
    }

    /// Wendet einen Schritt an und liefert seine Umkehrung.
    fn swap(&mut self, u: Undo) -> Undo {
        match u {
            Undo::Cells(list, calcs) => {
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
                Undo::Cells(inv, std::mem::replace(&mut self.view.calcs, calcs))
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
                v.edits = s.edits;
                v.calcs = s.calcs;
                Undo::Structure(Box::new(old))
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Bearbeitungsstand, den „Wiederholen“ herstellen würde
    pub fn redo_revision(&self) -> Option<u64> {
        self.redo.last().map(|r| r.0)
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        if let Some((rev, u)) = self.undo.pop() {
            let inv = self.swap(u);
            self.redo.push((self.revision, inv));
            self.set_revision(rev);
        }
    }

    pub fn redo(&mut self) {
        if let Some((rev, u)) = self.redo.pop() {
            let inv = self.swap(u);
            self.undo.push((self.revision, inv));
            self.set_revision(rev);
        }
    }

    pub fn set_cells(&mut self, cells: impl IntoIterator<Item = (u64, usize, String)>) {
        let seq = self.view.rules.len() as u32;
        let mut list = vec![];
        let formulas: HashSet<Target> = self.view.calcs.iter().map(|c| c.target).collect();
        let mut gone = HashSet::new();
        let mut old = self.view.reader();
        for (row, col, text) in cells {
            let Some(src) = self.view.row_src(row) else { continue };
            if self.view.cols.is_none() {
                self.view.width.fetch_max(col + 1, Relaxed);
            } else if col >= self.view.n_cols() {
                continue;
            }
            let c = self.view.cell_col(row, col);
            let t = Target::Cell(src, c);
            let was_formula = formulas.contains(&t) && gone.insert(t);
            if was_formula || old.cell(row, src, c) != text {
                list.push((src, c, Some(Edit { text, seq })));
            }
        }
        if list.is_empty() {
            return;
        }
        let mut calcs = self.view.calcs.clone();
        if !gone.is_empty() {
            Arc::make_mut(&mut calcs).retain(|c| !gone.contains(&c.target));
        }
        list.reverse(); // swap() arbeitet rückwärts
        let inv = self.swap(Undo::Cells(list, calcs));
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

    fn splice_new(&mut self, at: u64, count: u32) {
        let piece = Piece { start: self.new_rows as u64, len: count as u64, new: true };
        self.new_rows += count;
        self.view.rows = Some(Arc::new(self.row_map().splice(at.min(self.view.n_rows()), 0, Some(piece))));
    }

    /// Strukturänderungen setzen einen fertigen Zeilenindex voraus.
    pub fn insert_rows(&mut self, at: u64, count: u32) {
        if !self.ready() || count == 0 {
            return;
        }
        self.change(|d| {
            d.splice_new(at, count);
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
        if count > 0 {
            self.delete_runs(std::slice::from_ref(&(at..at + count)));
        }
    }

    /// Löscht mehrere Zeilenbereiche in einem Schritt. `runs` ist aufsteigend und ohne Überschneidung.
    pub fn delete_runs(&mut self, runs: &[std::ops::Range<u64>]) {
        if !self.ready() || runs.is_empty() {
            return;
        }
        self.change(|d| {
            d.view.rows = Some(Arc::new(d.row_map().without(runs)));
            let before = |row: u64| runs.iter().take_while(|r| r.start < row).map(|r| r.end.min(row) - r.start).sum::<u64>();
            let f = &mut d.view.fmt;
            for m in [&mut f.header_row, &mut f.unit_row] {
                *m = m.filter(|r| !runs.iter().any(|x| x.contains(r))).map(|r| r - before(r));
            }
            f.data_start -= before(f.data_start);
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
        let col = match vals {
            Some(v) => calc::virt_col(&self.view, name, unit, v),
            None => VirtCol { name: name.into(), unit: unit.into(), ..Default::default() },
        };
        self.change(|d| {
            d.add_col(at, replace, col);
        });
    }

    /// Spaltenname mit Einheit, wenn die Datei keine eigene Zeile für Einheiten hat. Sonst bliebe sie unsichtbar.
    pub fn titled(&self, name: &str, unit: &str) -> String {
        let f = &self.view.fmt;
        if f.unit_row.is_none() && f.header_row.is_some() && !unit.is_empty() { format!("{name} [{unit}]") } else { name.to_owned() }
    }

    /// Hält für die zuletzt angelegten `n` Spalten fest, wie sie entstanden sind.
    pub fn note_last(&mut self, n: usize, note: &str) {
        for c in Arc::make_mut(&mut self.view.virt).iter_mut().rev().take(n) {
            // Direkt nach dem Anlegen gibt es nur diesen einen Besitzer, kopiert wird also nichts.
            if let Some(c) = Arc::get_mut(c) {
                c.note = note.to_owned();
            }
        }
    }

    /// Fügt Spalten aus Name, Einheit und Werten am Ende an, gemeinsam als ein Schritt. Eingefügte Spalten
    /// mit demselben Namen werden ersetzt. Liefert, wo sie stehen.
    pub fn put_columns(&mut self, list: &[(String, String, Vec<f64>)]) -> Vec<ColSrc> {
        if !self.ready() {
            return vec![];
        }
        let mut out = vec![];
        self.change(|d| {
            for (name, unit, vals) in list {
                let v = &d.view;
                let shown = d.titled(name, unit);
                let old = (0..v.n_cols()).find(|&c| matches!(v.col_src(c), ColSrc::Virt(_)) && v.col_name(c) == shown);
                let col = calc::virt_col(v, &shown, unit, vals);
                let at = old.unwrap_or(v.n_cols());
                out.push(ColSrc::Virt(d.add_col(at, old.is_some(), col)));
            }
        });
        out
    }

    fn add_col(&mut self, at: usize, replace: bool, col: VirtCol) -> u32 {
        let mut l = self.col_list();
        let k = self.view.virt.len() as u32;
        Arc::make_mut(&mut self.view.virt).push(Arc::new(col));
        if replace && at < l.len() {
            l[at] = ColSrc::Virt(k);
        } else {
            l.insert(at.min(l.len()), ColSrc::Virt(k));
        }
        self.view.cols = Some(Arc::new(l));
        k
    }

    // ---- Formeln ---------------------------------------------------------------------

    fn bind(&self, text: &str) -> Result<Vec<Tok>, String> {
        calc::bind(&self.view, &Names::new(&self.view), text)
    }

    /// Neue Spalte, deren Werte einer Formel folgen.
    pub fn add_formula_col(&mut self, at: usize, name: &str, unit: &str, text: &str) -> Result<(), String> {
        let toks = self.bind(text)?;
        let col = VirtCol { name: name.into(), unit: unit.into(), ..Default::default() };
        self.change(|d| {
            let target = Target::Col(d.add_col(at, false, col));
            Arc::make_mut(&mut d.view.calcs).push(Calc { target, toks });
        });
        Ok(())
    }

    fn put_formulas(&mut self, list: Vec<(Target, Vec<Tok>)>) {
        let set: HashSet<Target> = list.iter().map(|x| x.0).collect();
        let calcs = Arc::make_mut(&mut self.view.calcs);
        calcs.retain(|c| !set.contains(&c.target));
        calcs.extend(list.into_iter().map(|(target, toks)| Calc { target, toks }));
    }

    pub fn set_formula(&mut self, row: u64, col: usize, text: &str) -> Result<(), String> {
        let toks = self.bind(text)?;
        let src = self.view.row_src(row).ok_or("Die Zeile gibt es nicht")?;
        let target = Target::Cell(src, self.view.cell_col(row, col));
        self.change(|d| d.put_formulas(vec![(target, toks)]));
        Ok(())
    }

    pub fn set_column_formula(&mut self, col: usize, text: &str) -> Result<(), String> {
        let ColSrc::Virt(k) = self.view.col_src(col) else { return Err("Diese Spalte ist nicht berechnet".into()) };
        let toks = self.bind(text)?;
        self.change(|d| d.put_formulas(vec![(Target::Col(k), toks)]));
        Ok(())
    }

    fn formula_of(&self, t: Target) -> Option<(String, Option<&str>)> {
        let c = self.view.calcs.iter().find(|c| c.target == t)?;
        let text = format!("={}", calc::render(&self.view, &Names::new(&self.view), &c.toks));
        Some((text, self.calc_errors.get(&t).map(String::as_str)))
    }

    /// Formeltext und Fehlermeldung einer Zelle.
    pub fn cell_formula(&self, row: u64, col: usize) -> Option<(String, Option<&str>)> {
        self.formula_of(Target::Cell(self.view.row_src(row)?, self.view.cell_col(row, col)))
    }

    pub fn column_formula(&self, col: usize) -> Option<(String, Option<&str>)> {
        match self.view.col_src(col) {
            ColSrc::Virt(k) => self.formula_of(Target::Col(k)),
            ColSrc::Orig(_) => None,
        }
    }

    /// Füllt sehr viele Zeilen aus. Statt einer Formel je Zelle entsteht eine für die ganze Spalte.
    fn fill_columns(&mut self, rows: std::ops::Range<u64>, cols: std::ops::Range<usize>) -> Result<(), String> {
        let v = &self.view;
        let (start, end) = (v.fmt.data_start, v.n_rows());
        if rows.start < start {
            return Err("Beginne mit einer Datenzeile. Kopfzeilen lassen sich nicht über so viele Zeilen ausfüllen.".into());
        }
        let names = Names::new(v);
        let outside = (rows.start - start) + (end - rows.end);
        let mut jobs = vec![];
        for c in cols {
            let (src, name) = (v.col_src(c), v.col_name(c));
            let own = v.row_src(rows.start).map(|r| Target::Cell(r, src));
            let first = v.cell(rows.start, c);
            let text = match v.calcs.iter().find(|c| Some(c.target) == own) {
                Some(f) => calc::as_column(v, &names, &f.toks, rows.start, src)
                    .map_err(|e| format!("Die Formel in „{name}“ lässt sich nicht auf so viele Zeilen übertragen. {e}"))?,
                None if first.trim().is_empty() => "NV".into(),
                None if super::parse::parse_num(first.as_bytes(), v.fmt.decimal).is_some_and(f64::is_finite) => {
                    first.trim().replace(v.fmt.decimal as char, ",")
                }
                None => return Err(format!("Text lässt sich auf höchstens {CELLS_MAX} Zellen auf einmal ausfüllen.")),
            };
            // Was über und unter dem Bereich steht, bleibt erhalten.
            let blank = match src {
                ColSrc::Virt(k) => {
                    let c = &v.virt[k as usize];
                    let empty = c.vals.iter().chain(c.new_vals.values()).all(|x| x.is_nan());
                    empty && !v.calcs.iter().any(|c| c.target == Target::Col(k))
                }
                ColSrc::Orig(_) => false,
            };
            let mut keep = vec![];
            let mut text = text;
            if outside > 0 && blank {
                text = format!("WENN(UND(ZEILE >= {}; ZEILE <= {}); {text}; NV)", rows.start - start + 1, rows.end - start);
            } else if outside > CELLS_MAX {
                return Err(format!("In „{name}“ stehen außerhalb des Bereichs schon Werte. Fülle bis zur letzten Zeile aus oder nimm eine neue Spalte."));
            } else {
                keep.extend((start..rows.start).chain(rows.end..end));
            }
            if matches!(src, ColSrc::Orig(_)) {
                let label = |r: &u64| Some(*r) != v.fmt.header_row && Some(*r) != v.fmt.unit_row && !v.cell(*r, c).is_empty();
                keep.extend((v.fmt.table_top()..start).filter(label));
            }
            let keep: Vec<_> = keep.into_iter().filter_map(|r| Some((v.row_src(r)?, v.cell(r, c)))).collect();
            jobs.push((c, src, name, v.col_unit(c), self.bind(&text)?, keep));
        }
        self.change(|d| {
            for (c, src, name, unit, mut toks, keep) in jobs {
                let inside = |v: &View, r: RowSrc| calc::logical(v, r).is_some_and(|r| rows.contains(&r));
                let v = d.view.clone();
                Arc::make_mut(&mut d.view.calcs).retain(|c| !matches!(c.target, Target::Cell(r, c) if c == src && inside(&v, r)));
                Arc::make_mut(&mut d.view.edits).retain(|r, m| {
                    if m.contains_key(&src) && inside(&v, *r) {
                        m.remove(&src);
                    }
                    !m.is_empty()
                });
                let k = match src {
                    ColSrc::Virt(k) => k,
                    ColSrc::Orig(_) => {
                        let k = d.add_col(c, true, VirtCol { name, unit, ..Default::default() });
                        // Andere Formeln meinen jetzt die neue Spalte. Zeilen über der Tabelle behalten ihre Zellen.
                        let top = v.fmt.table_top();
                        let table = |r: RowSrc| calc::logical(&v, r).is_some_and(|r| r >= top);
                        let new = |t: &mut Tok| match t {
                            Tok::Col(c) if *c == src => *c = ColSrc::Virt(k),
                            Tok::Cell { row, col, .. } if *col == src && table(*row) => *col = ColSrc::Virt(k),
                            _ => {}
                        };
                        for c in Arc::make_mut(&mut d.view.calcs) {
                            if let Target::Cell(r, t) = &mut c.target
                                && *t == src && table(*r)
                            {
                                *t = ColSrc::Virt(k);
                            }
                            c.toks.iter_mut().for_each(new);
                        }
                        toks.iter_mut().for_each(new);
                        k
                    }
                };
                keep.into_iter().for_each(|(r, t)| d.view.put_edit(r, ColSrc::Virt(k), t));
                d.put_formulas(vec![(Target::Col(k), toks)]);
            }
        });
        Ok(())
    }

    /// Füllt Wert oder Formel der ersten Zeile nach unten aus; Bezüge ohne `$` wandern mit.
    pub fn fill_down(&mut self, rows: std::ops::Range<u64>, cols: std::ops::Range<usize>) -> Result<(), String> {
        let n = rows.end - rows.start;
        if n < 2 {
            return Err("Markiere die Ausgangszelle zusammen mit den Zellen darunter.".into());
        }
        if n.saturating_mul(cols.len() as u64) > CELLS_MAX {
            return self.fill_columns(rows, cols);
        }
        let names = Names::new(&self.view);
        let v = &self.view;
        let (mut formulas, mut values) = (vec![], vec![]);
        for c in cols {
            let cell = |r: u64| Some((v.row_src(r)?, v.cell_col(r, c)));
            let first = cell(rows.start).map(|(r, c)| Target::Cell(r, c));
            let first = v.calcs.iter().find(|c| Some(c.target) == first);
            for r in rows.start + 1..rows.end {
                let Some((row, col)) = cell(r) else { continue };
                match first {
                    Some(f) => formulas.push((Target::Cell(row, col), calc::shifted(v, &names, &f.toks, r - rows.start))),
                    None => values.push((row, col, v.cell(rows.start, c))),
                }
            }
        }
        self.change(|d| {
            let set: HashSet<Target> = values.iter().map(|x| Target::Cell(x.0, x.1)).collect();
            Arc::make_mut(&mut d.view.calcs).retain(|c| !set.contains(&c.target));
            values.into_iter().for_each(|(r, c, t)| d.view.put_edit(r, c, t));
            d.put_formulas(formulas);
        });
        Ok(())
    }

    /// Fügt über den Daten eine Zeile mit einem Kennwert je Spalte ein, z. B. `MITTELWERT`.
    pub fn add_summary(&mut self, func: &str, label: &str, cols: &[usize]) -> Result<u64, String> {
        if !self.ready() {
            return Err("Die Datei wird noch gelesen.".into());
        }
        let names = Names::new(&self.view);
        let at = self.view.fmt.data_start;
        let cols: Vec<usize> = cols.iter().copied().filter(|&c| self.view.kind(c) == detect::Kind::Number || self.column_formula(c).is_some()).collect();
        if cols.is_empty() {
            return Err("Die Auswahl enthält keine Zahlenspalte.".into());
        }
        let bind = |c: &usize| Ok((*c, calc::bind(&self.view, &names, &format!("{func}([{}])", names.keys[*c]))?));
        let toks: Vec<(usize, Vec<Tok>)> = cols.iter().map(bind).collect::<Result<_, String>>()?;
        let free = (0..self.view.n_cols()).find(|c| !cols.contains(c));
        self.change(|d| {
            d.splice_new(at, 1);
            d.view.fmt.data_start = at + 1;
            let src = d.view.row_src(at).unwrap();
            if let Some(c) = free {
                let c = d.view.cell_col(at, c);
                d.view.put_edit(src, c, label.to_owned());
            }
            let list = toks.into_iter().map(|(c, t)| (Target::Cell(src, d.view.cell_col(at, c)), t)).collect();
            d.put_formulas(list);
        });
        Ok(at)
    }

    /// Passen die Formelergebnisse nicht mehr zum Inhalt?
    pub fn calc_pending(&self) -> bool {
        !self.view.calcs.is_empty() && self.calc_for != self.revision
    }

    /// Übernimmt Ergebnisse für den Stand `rev`; ältere verfallen.
    pub fn apply_results(&mut self, rev: u64, results: Results) {
        if rev != self.revision {
            return;
        }
        self.calc_for = rev;
        self.calc_errors.clear();
        let mut changed = false;
        for (t, o, e) in results {
            if let Some(e) = e {
                self.calc_errors.insert(t, e);
            }
            match (t, o) {
                (Target::Col(k), Outcome::Col(c)) => {
                    let old = &self.view.virt[k as usize];
                    let same = old.first == c.first
                        && old.vals.len() == c.vals.len()
                        && old.vals.iter().zip(&c.vals).all(|(a, b)| a.to_bits() == b.to_bits())
                        && old.new_vals == c.new_vals;
                    if !same {
                        Arc::make_mut(&mut self.view.virt)[k as usize] = c;
                        changed = true;
                    }
                }
                (Target::Cell(r, c), Outcome::Text(text)) => {
                    let old = self.view.edits.get(&r).and_then(|m| m.get(&c)).map(|e| &e.text);
                    if old != Some(&text) {
                        self.view.put_edit(r, c, text);
                        changed = true;
                    }
                }
                _ => {}
            }
        }
        if changed {
            self.stamp = next_revision();
        }
    }

    /// Rechnet sofort und wartet auf das Ergebnis.
    pub fn recalc(&mut self) {
        if self.calc_pending()
            && let Some(r) = calc::run(self.view.clone(), &Progress::default())
        {
            self.apply_results(self.revision, r);
        }
    }

    /// Ersetzen über die ganze Datei. Die Regel wirkt beim Lesen und kostet sofort nichts.
    pub fn add_rule(&mut self, rule: Rule) {
        self.change(|d| Arc::make_mut(&mut d.view.rules).push(rule));
    }
}
