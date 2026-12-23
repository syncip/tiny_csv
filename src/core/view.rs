//! Unveränderlicher, billig klonbarer Blick auf eine Datei samt Änderungen.
//!
//! Die Originaldatei bleibt unangetastet (Memory-Mapping). Änderungen liegen als dünne
//! Ebenen darüber: Zeilen- und Spaltenzuordnung, berechnete Spalten, Ersetzungsregeln
//! und einzelne Zelländerungen.

use super::calc::{Calc, Target};
use super::detect::{Enc, Format, Kind, decode_cp1252};
use super::job::Progress;
use super::timefmt::Pattern;
use super::scan::{Patterns, in_field};
use super::parse::{self, nth_field, parse_as, parse_num, parse_row_f32, parse_row_f64, split_offsets, time_kind, trim_field};
use memchr::{memchr, memchr_iter, memchr2, memchr2_iter};
use parking_lot::{Mutex, RwLock};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

pub enum Data {
    Map(memmap2::Mmap),
    Owned(Vec<u8>),
    /// Übersetzte Tabelle in einer Datei, die sich beim Schließen löscht. Die Abbildung muss zuerst enden.
    Temp(memmap2::Mmap, std::fs::File),
}

impl std::ops::Deref for Data {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Data::Map(m) | Data::Temp(m, _) => m,
            Data::Owned(v) => v,
        }
    }
}

/// Größter Abstand der gespeicherten Zeilenanfänge
const STRIDE_MAX: usize = 64;
/// So viele Bytes liegen höchstens etwa zwischen zwei gespeicherten Zeilenanfängen.
const STRIDE_BYTES: usize = 4096;
const CHUNK: usize = 8 << 20;
/// Aus mehr Spaltenfolgen wird eine Zeile Feld für Feld gelesen.
const MAX_RUNS: usize = 8;

#[derive(Default)]
struct IndexState {
    /// Byte-Position jeder `stride`-ten Zeile
    offsets: Vec<u64>,
    stride: u64,
    rows: u64,
}

#[derive(Default)]
pub struct Index {
    state: RwLock<IndexState>,
    done: AtomicBool,
}

impl Index {
    pub fn rows(&self) -> u64 {
        self.state.read().rows
    }
    pub fn is_done(&self) -> bool {
        self.done.load(Relaxed)
    }

    /// Baut den Index blockweise parallel auf; fertige Zeilen sind sofort lesbar.
    pub fn build(&self, data: &[u8], start: usize, quoted: bool, p: &Progress) {
        p.total.store((data.len() - start) as u64, Relaxed);
        let mut offsets_len = 0u64; // bisher gesehene Zeilenanfänge
        let stride = stride(&data[start..]);
        {
            let mut st = self.state.write();
            st.stride = stride;
            if start < data.len() {
                st.offsets.push(start as u64);
                offsets_len = 1;
            }
        }
        let mut in_quotes = false;
        let mut pos = start;
        // Klein anfangen, damit die ersten Zeilen sofort erscheinen.
        let mut chunk = 1 << 20;
        while pos < data.len() {
            if p.cancelled() {
                return;
            }
            let end = (pos + chunk * rayon::current_num_threads().max(1)).min(data.len());
            let parts: Vec<(usize, [Vec<u32>; 2], bool)> = data[pos..end]
                .par_chunks(chunk)
                .enumerate()
                .map(|(i, c)| {
                    let base = pos + i * chunk;
                    if !quoted {
                        return (base, [memchr_iter(b'\n', c).map(|p| p as u32).collect(), vec![]], false);
                    }
                    let mut nl = [vec![], vec![]];
                    let mut odd = false;
                    for p in memchr2_iter(b'\n', b'"', c) {
                        if c[p] == b'"' {
                            odd = !odd;
                        } else {
                            nl[odd as usize].push(p as u32);
                        }
                    }
                    (base, nl, odd)
                })
                .collect();
            let mut st = self.state.write();
            for (base, nl, odd) in parts {
                let list = &nl[in_quotes as usize];
                // Der k-te Umbruch hier beginnt Zeile offsets_len + k.
                let mut k = (stride - offsets_len % stride) % stride;
                while (k as usize) < list.len() {
                    let begin = base + list[k as usize] as usize + 1;
                    if begin < data.len() {
                        st.offsets.push(begin as u64);
                    }
                    k += stride;
                }
                offsets_len += list.len() as u64;
                in_quotes ^= odd;
            }
            // Die letzte begonnene Zeile zählt erst, wenn sie vollständig ist.
            st.rows = offsets_len.saturating_sub(1);
            if end == data.len() && offsets_len > 0 && !ends_with_row_break(data, in_quotes) {
                st.rows = offsets_len;
            }
            drop(st);
            p.add((end - pos) as u64);
            pos = end;
            chunk = CHUNK;
        }
        self.done.store(true, Relaxed);
    }
}

/// Je breiter die Zeilen, desto dichter liegen die gespeicherten Anfänge: Sonst müsste jeder Sprung
/// Hunderte KB nach Umbrüchen absuchen. Die dichteste von mehreren Stichproben zählt, damit der
/// Index auch dann klein bleibt, wenn nur ein Teil der Datei breite Zeilen hat.
fn stride(data: &[u8]) -> u64 {
    const PART: usize = 64 << 10;
    let most = (0..8)
        .map(|i| {
            let a = data.len().saturating_sub(PART) / 7 * i;
            let part = &data[a..(a + PART).min(data.len())];
            memchr_iter(b'\n', part).count() * STRIDE_BYTES / part.len().max(1)
        })
        .max();
    most.unwrap_or(0).clamp(1, STRIDE_MAX) as u64
}

fn ends_with_row_break(data: &[u8], in_quotes: bool) -> bool {
    !in_quotes && data.last() == Some(&b'\n')
}

/// Anzahl Anführungszeichen ungerade heißt: Zeilenumbruch-Erkennung wäre unzuverlässig.
pub fn quotes_balanced(data: &[u8]) -> bool {
    data.par_chunks(CHUNK).map(|c| memchr_iter(b'"', c).count()).sum::<usize>() % 2 == 0
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub enum RowSrc {
    Orig(u64),
    New(u32),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub enum ColSrc {
    Orig(u32),
    Virt(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Piece {
    pub start: u64,
    pub len: u64,
    pub new: bool,
}

/// Logische Zeilen als Folge von Originalabschnitten und eingefügten Zeilen.
#[derive(Clone, Debug, PartialEq)]
pub struct RowMap {
    pub pieces: Vec<Piece>,
    cum: Vec<u64>,
}

impl RowMap {
    pub fn new(pieces: Vec<Piece>) -> Self {
        let pieces: Vec<Piece> = pieces.into_iter().filter(|p| p.len > 0).collect();
        let mut sum = 0;
        let cum = pieces
            .iter()
            .map(|p| {
                let s = sum;
                sum += p.len;
                s
            })
            .collect();
        Self { pieces, cum }
    }
    pub fn len(&self) -> u64 {
        self.cum.last().map_or(0, |c| c + self.pieces.last().unwrap().len)
    }
    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }
    pub fn get(&self, row: u64) -> Option<RowSrc> {
        let i = self.cum.partition_point(|&c| c <= row).checked_sub(1)?;
        let p = self.pieces[i];
        let off = row - self.cum[i];
        (off < p.len).then(|| if p.new { RowSrc::New((p.start + off) as u32) } else { RowSrc::Orig(p.start + off) })
    }
    /// Abschnitte, die den logischen Bereich abdecken: (logischer Beginn, Abschnitt).
    pub fn slice(&self, r: Range<u64>) -> Vec<(u64, Piece)> {
        let mut out = vec![];
        for (p, &c) in self.pieces.iter().zip(&self.cum) {
            let a = r.start.max(c);
            let b = r.end.min(c + p.len);
            if a < b {
                out.push((a, Piece { start: p.start + a - c, len: b - a, new: p.new }));
            }
        }
        out
    }
    pub fn splice(&self, at: u64, delete: u64, insert: Option<Piece>) -> Self {
        let mut v: Vec<Piece> = self.slice(0..at).into_iter().map(|x| x.1).collect();
        v.extend(insert);
        v.extend(self.slice(at + delete..self.len()).into_iter().map(|x| x.1));
        Self::new(v)
    }
    /// Ohne die Abschnitte in `runs`, die aufsteigend und ohne Überschneidung vorliegen.
    pub fn without(&self, runs: &[Range<u64>]) -> Self {
        let mut v = vec![];
        let mut k = 0;
        for (p, &c) in self.pieces.iter().zip(&self.cum) {
            let (mut at, end) = (c, c + p.len);
            while k < runs.len() && runs[k].start < end {
                let r = &runs[k];
                if r.start > at {
                    v.push(Piece { start: p.start + at - c, len: r.start - at, new: p.new });
                }
                at = at.max(r.end);
                if r.end > end {
                    break;
                }
                k += 1;
            }
            if at < end {
                v.push(Piece { start: p.start + at - c, len: end - at, new: p.new });
            }
        }
        Self::new(v)
    }
    pub fn logical(&self, src: RowSrc) -> Option<u64> {
        let (s, new) = match src {
            RowSrc::Orig(r) => (r, false),
            RowSrc::New(r) => (r as u64, true),
        };
        self.pieces
            .iter()
            .zip(&self.cum)
            .find(|(p, _)| p.new == new && (p.start..p.start + p.len).contains(&s))
            .map(|(p, c)| c + s - p.start)
    }
}

/// Berechnete oder eingefügte Spalte. `vals[i]` gehört zur Originalzeile `first + i`.
#[derive(Debug, Default)]
pub struct VirtCol {
    pub name: String,
    pub unit: String,
    pub first: u64,
    pub vals: Vec<f64>,
    pub new_vals: HashMap<u32, f64>,
    /// Woher die Werte stammen, fürs Protokoll
    pub note: String,
}

impl VirtCol {
    pub fn value(&self, row: RowSrc) -> f64 {
        match row {
            RowSrc::Orig(r) => {
                r.checked_sub(self.first).and_then(|i| self.vals.get(i as usize)).copied().unwrap_or(f64::NAN)
            }
            RowSrc::New(r) => self.new_vals.get(&r).copied().unwrap_or(f64::NAN),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub find: String,
    pub replace: String,
    pub whole_cell: bool,
    pub match_case: bool,
    pub col: Option<ColSrc>,
}

impl Rule {
    pub fn apply(&self, text: &str, col: ColSrc) -> Option<String> {
        if self.col.is_some_and(|c| c != col) {
            return None;
        }
        if self.whole_cell {
            let hit = if self.match_case { text == self.find } else { text.eq_ignore_ascii_case(&self.find) };
            return hit.then(|| self.replace.clone());
        }
        if self.find.is_empty() {
            return None;
        }
        if self.match_case {
            return text.contains(&self.find).then(|| text.replace(&self.find, &self.replace));
        }
        // ASCII-Kleinschreibung erhält alle Byte-Positionen.
        let (hay, needle) = (text.to_ascii_lowercase(), self.find.to_ascii_lowercase());
        let mut out = String::new();
        let mut last = 0;
        for (p, _) in hay.match_indices(&needle) {
            out += &text[last..p];
            out += &self.replace;
            last = p + needle.len();
        }
        (last > 0).then(|| out + &text[last..])
    }
}

/// Eine Zelländerung; `seq` ist die Zahl der Regeln, die bei der Eingabe schon galten.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub text: String,
    pub seq: u32,
}

pub type Edits = HashMap<RowSrc, BTreeMap<ColSrc, Edit>>;

/// Lückenlose Spalten ab `first`; `single` sind Zeitspalten darunter, die einzeln zu lesen sind.
struct Dense {
    first: usize,
    single: Vec<usize>,
    rules: Option<Patterns>,
}

struct RowFields {
    start: usize,
    offs: Vec<u32>,
}

/// Vom Benutzer festgelegter Spaltentyp, bei Zeitangaben auf Wunsch mit eigenem Format.
#[derive(Clone, PartialEq, Debug)]
pub struct ColType {
    pub kind: Kind,
    pub pattern: Option<Arc<Pattern>>,
}

impl From<Kind> for ColType {
    fn from(kind: Kind) -> Self {
        Self { kind, pattern: None }
    }
}

/// Welche Zahlen einer Spalte als ungültig gelten und was an ihre Stelle tritt.
#[derive(Clone, Default, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Invalid {
    /// Ersatzwerte für Aussetzer, z. B. −999
    pub codes: Vec<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// Fester Wert für alles, was ungültig oder nicht lesbar ist; sonst bleibt eine Lücke
    pub fill: Option<f64>,
}

impl Invalid {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    #[inline]
    pub fn rejects(&self, v: f64) -> bool {
        self.min.is_some_and(|m| v < m)
            || self.max.is_some_and(|m| v > m)
            || self.codes.iter().any(|c| (v - c).abs() <= c.abs() * 1e-12)
    }

    /// Wie `rejects` in der Genauigkeit von Heatmap und 3D.
    #[inline]
    fn rejects_f32(&self, v: f32) -> bool {
        self.min.is_some_and(|m| v < m as f32)
            || self.max.is_some_and(|m| v > m as f32)
            || self.codes.iter().any(|&c| (v - c as f32).abs() <= (c as f32).abs() * 2.4e-7)
    }
}

/// Regeln für ungültige Werte und ihre Zuordnung zu den Spalten der Datei.
#[derive(Default, PartialEq, Debug)]
pub struct InvalidMap {
    rules: Vec<Invalid>,
    /// Je Originalspalte die Nummer der Regel ab 1, sonst 0
    of: Vec<u16>,
}

impl InvalidMap {
    /// Spätere Regeln gehen vor. Berechnete Spalten bleiben außen vor, ihre Quellen sind schon bereinigt.
    pub fn new(list: impl IntoIterator<Item = (Invalid, Vec<ColSrc>)>) -> Self {
        let mut m = Self::default();
        for (rule, cols) in list.into_iter().filter(|r| !r.0.is_empty()).take(u16::MAX as usize) {
            m.rules.push(rule);
            for c in cols {
                let ColSrc::Orig(i) = c else { continue };
                let i = i as usize;
                if m.of.len() <= i {
                    m.of.resize(i + 1, 0);
                }
                m.of[i] = m.rules.len() as u16;
            }
        }
        m
    }

    /// Regeln mit den Spalten, für die sie gelten
    pub fn list(&self) -> Vec<(Invalid, Vec<ColSrc>)> {
        let cols = |k: usize| (0..self.of.len()).filter(|&i| self.of[i] as usize == k + 1).map(|i| ColSrc::Orig(i as u32)).collect();
        self.rules.iter().enumerate().map(|(k, r)| (r.clone(), cols(k))).collect()
    }

    #[inline]
    pub fn get(&self, c: ColSrc) -> Option<&Invalid> {
        let ColSrc::Orig(i) = c else { return None };
        self.rules.get((*self.of.get(i as usize)? as usize).wrapping_sub(1))
    }
}

/// Herkunft einer Diagrammachse.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Axis {
    /// Laufende Nummer
    Row,
    Col(ColSrc),
    /// Datum und Uhrzeit aus zwei Spalten, zusammen ein Zeitstempel
    Pair(ColSrc, ColSrc),
}

impl Axis {
    pub fn cols(self) -> impl Iterator<Item = ColSrc> {
        let (a, b) = match self {
            Axis::Row => (None, None),
            Axis::Col(c) => (Some(c), None),
            Axis::Pair(d, t) => (Some(d), Some(t)),
        };
        a.into_iter().chain(b)
    }

    /// Überträgt die Spalten, z. B. nach dem Speichern; fehlt eine, bleibt `None`.
    pub fn map(self, f: impl Fn(ColSrc) -> Option<ColSrc>) -> Option<Self> {
        Some(match self {
            Axis::Row => Axis::Row,
            Axis::Col(c) => Axis::Col(f(c)?),
            Axis::Pair(d, t) => Axis::Pair(f(d)?, f(t)?),
        })
    }
}

/// Liefert dieselben Texte wie `View::cell_src`, zerlegt dafür aber nicht die ganze Zeile.
/// Am schnellsten geht es Zeile für Zeile und in jeder Zeile von links nach rechts.
pub(super) struct CellReader<'a> {
    v: &'a View,
    /// Originalzeile, zu der `line` gehört, und Beginn der nächsten
    row: u64,
    line: &'a [u8],
    next: usize,
    /// Zuletzt gelesenes Feld und sein Beginn in `line`
    field: usize,
    pos: usize,
}

impl CellReader<'_> {
    pub fn cell(&mut self, row: u64, src: RowSrc, c: ColSrc) -> String {
        let v = self.v;
        let (RowSrc::Orig(r), ColSrc::Orig(i)) = (src, c) else { return v.cell_src(row, src, c) };
        if v.edits.get(&src).is_some_and(|m| m.contains_key(&c)) {
            return v.cell_src(row, src, c);
        }
        if r != self.row {
            let start = if self.row.checked_add(1) == Some(r) { self.next } else { v.orig_start(r) };
            (self.line, self.next) = v.line_at(start);
            (self.row, self.field, self.pos) = (r, 0, 0);
        }
        let i = i as usize;
        if i < self.field {
            (self.field, self.pos) = (0, 0);
        }
        let rest = &self.line[self.pos..];
        let Some(raw) = nth_field(rest, v.fmt.delim, i - self.field) else { return String::new() };
        self.pos += raw.as_ptr() as usize - rest.as_ptr() as usize;
        self.field = i;
        v.run_rules(v.decode(raw), row, c, 0)
    }
}

#[derive(Clone)]
pub struct View {
    pub data: Arc<Data>,
    pub index: Arc<Index>,
    pub fmt: Format,
    pub width: Arc<AtomicUsize>,
    pub rows: Option<Arc<RowMap>>,
    pub cols: Option<Arc<Vec<ColSrc>>>,
    /// Zahl der Originalspalten, die `cols` kennt; weitere Felder werden beim Speichern angehängt.
    pub cols_base: usize,
    pub virt: Arc<Vec<Arc<VirtCol>>>,
    pub rules: Arc<Vec<Rule>>,
    pub edits: Arc<Edits>,
    /// Vom Benutzer festgelegte Spaltentypen
    pub types: Arc<HashMap<ColSrc, ColType>>,
    /// Vom Benutzer festgelegte Einheiten; sie gehen der Einheitenzeile vor
    pub units: Arc<HashMap<ColSrc, String>>,
    /// Welche Zahlen als ungültig gelten; die Datei selbst bleibt unverändert
    pub invalid: Arc<InvalidMap>,
    /// Formeln; ihre Ergebnisse stehen in `virt` und `edits`
    pub calcs: Arc<Vec<Calc>>,
    /// Zeilen ab hier zählen nicht mit (Ausschnitt für die Heatmap).
    pub end: Option<u64>,
    cache: Arc<Mutex<HashMap<u64, Arc<RowFields>>>>,
}

impl View {
    pub fn new(data: Arc<Data>, fmt: Format, width: usize) -> Self {
        Self {
            data,
            index: Arc::default(),
            fmt,
            width: Arc::new(AtomicUsize::new(width)),
            rows: None,
            cols: None,
            cols_base: 0,
            virt: Arc::default(),
            rules: Arc::default(),
            edits: Arc::default(),
            types: Arc::default(),
            units: Arc::default(),
            invalid: Arc::default(),
            calcs: Arc::default(),
            end: None,
            cache: Arc::default(),
        }
    }

    /// Blick auf den Dateianfang mit anderer Zerlegung, für die Vorschau im Einlesemenü.
    pub fn probe(base: &View, fmt: &Format) -> Self {
        let data = &base.data[..];
        let cut = data.len().min(4 << 20);
        let cut = if cut < data.len() { memchr::memrchr(b'\n', &data[..cut]).map_or(cut, |p| p + 1) } else { cut };
        let v = Self::new(base.data.clone(), fmt.clone(), Self::measure(data, fmt.delim));
        v.index.build(&data[..cut], if fmt.bom { 3 } else { 0 }, fmt.quoted_newlines, &Progress::default());
        v
    }

    /// Größte Spaltenzahl in den ersten Zeilen.
    pub fn measure(data: &[u8], delim: u8) -> usize {
        data.split(|&b| b == b'\n').take(500).map(|l| split_offsets(l, delim).len() - 1).max().unwrap_or(1)
    }

    pub fn n_rows(&self) -> u64 {
        let n = self.rows.as_ref().map_or_else(|| self.index.rows(), |m| m.len());
        self.end.map_or(n, |e| n.min(e))
    }
    pub fn n_data_rows(&self) -> u64 {
        self.n_rows().saturating_sub(self.fmt.data_start)
    }
    pub fn n_cols(&self) -> usize {
        self.cols.as_ref().map_or_else(|| self.width.load(Relaxed), |c| c.len())
    }
    pub fn row_src(&self, row: u64) -> Option<RowSrc> {
        match &self.rows {
            Some(m) => m.get(row),
            None => (row < self.index.rows()).then_some(RowSrc::Orig(row)),
        }
    }
    pub fn col_src(&self, col: usize) -> ColSrc {
        self.cols.as_ref().and_then(|c| c.get(col).copied()).unwrap_or(ColSrc::Orig(col as u32))
    }
    /// In Metadatenzeilen gilt die ursprüngliche Spaltenfolge.
    pub fn cell_col(&self, row: u64, col: usize) -> ColSrc {
        if row < self.fmt.table_top() { ColSrc::Orig(col as u32) } else { self.col_src(col) }
    }
    pub(super) fn pieces(&self, r: Range<u64>) -> Vec<(u64, Piece)> {
        match &self.rows {
            Some(m) => m.slice(r),
            None => vec![(r.start, Piece { start: r.start, len: r.end - r.start, new: false })],
        }
    }

    // ---- Originalbytes -------------------------------------------------------------

    fn row_end(&self, start: usize) -> usize {
        let d = &self.data[..];
        if !self.fmt.quoted_newlines {
            return memchr(b'\n', &d[start..]).map_or(d.len(), |p| start + p);
        }
        let mut i = start;
        let mut q = false;
        while let Some(p) = memchr2(b'\n', b'"', &d[i..]) {
            if d[i + p] == b'"' {
                q = !q;
            } else if !q {
                return i + p;
            }
            i += p + 1;
        }
        d.len()
    }

    /// Byte-Beginn einer Originalzeile; `rows()` selbst liefert das Dateiende.
    pub fn orig_start(&self, row: u64) -> usize {
        let (mut pos, rows, skip) = {
            let st = self.index.state.read();
            if row >= st.rows {
                return self.data.len();
            }
            (st.offsets[(row / st.stride) as usize] as usize, st.rows, row % st.stride)
        };
        debug_assert!(row < rows);
        for _ in 0..skip {
            pos = self.row_end(pos) + 1;
        }
        pos.min(self.data.len())
    }

    fn line_at(&self, start: usize) -> (&[u8], usize) {
        let end = self.row_end(start);
        let l = &self.data[start..end];
        (l.strip_suffix(b"\r").unwrap_or(l), (end + 1).min(self.data.len()))
    }

    pub fn orig_line(&self, row: u64) -> &[u8] {
        self.line_at(self.orig_start(row)).0
    }

    /// Läuft über aufeinanderfolgende Originalzeilen.
    pub fn scan_orig(&self, r: Range<u64>, mut f: impl FnMut(u64, &[u8])) {
        let mut pos = self.orig_start(r.start);
        for row in r {
            let (l, next) = self.line_at(pos);
            f(row, l);
            pos = next;
        }
    }

    fn fields(&self, row: u64) -> Arc<RowFields> {
        if let Some(f) = self.cache.lock().get(&row) {
            return f.clone();
        }
        let start = self.orig_start(row);
        let (line, _) = self.line_at(start);
        let offs = split_offsets(line, self.fmt.delim);
        self.width.fetch_max(offs.len() - 1, Relaxed);
        let f = Arc::new(RowFields { start, offs });
        let mut c = self.cache.lock();
        if c.len() > 2000 {
            c.clear();
        }
        c.insert(row, f.clone());
        f
    }

    pub fn decode(&self, raw: &[u8]) -> String {
        let raw = match raw {
            [b'"', inner @ .., b'"'] => {
                if memchr(b'"', inner).is_some() {
                    return self.decode_plain(inner).replace("\"\"", "\"");
                }
                inner
            }
            r => r,
        };
        self.decode_plain(raw)
    }

    fn decode_plain(&self, raw: &[u8]) -> String {
        match self.fmt.enc {
            Enc::Utf8 => String::from_utf8_lossy(raw).into_owned(),
            Enc::Cp1252 => decode_cp1252(raw),
        }
    }

    // ---- Zellen --------------------------------------------------------------------

    pub fn format_value(&self, v: f64) -> String {
        if v.is_nan() {
            return String::new();
        }
        let a = v.abs();
        let mut s = if a != 0.0 && !(1e-4..1e15).contains(&a) {
            format!("{v:.9e}")
        } else {
            let digits = if a >= 1.0 { (9 - a.log10().floor() as i32).clamp(0, 9) } else { 9 };
            let mut s = format!("{v:.*}", digits as usize);
            if s.contains('.') {
                s.truncate(s.trim_end_matches('0').trim_end_matches('.').len());
            }
            s
        };
        if self.fmt.decimal != b'.' {
            s = s.replace('.', ",");
        }
        s
    }

    fn run_rules(&self, mut text: String, row: u64, col: ColSrc, seq: u32) -> String {
        if row >= self.fmt.data_start {
            for r in self.rules.iter().skip(seq as usize) {
                if let Some(t) = r.apply(&text, col) {
                    text = t;
                }
            }
        }
        text
    }

    /// Text einer Zelle an logischer Position, inklusive aller Änderungen.
    pub fn cell(&self, row: u64, col: usize) -> String {
        let Some(src) = self.row_src(row) else { return String::new() };
        self.cell_src(row, src, self.cell_col(row, col))
    }

    pub fn cell_src(&self, row: u64, src: RowSrc, c: ColSrc) -> String {
        if let Some(e) = self.edits.get(&src).and_then(|m| m.get(&c)) {
            return self.run_rules(e.text.clone(), row, c, e.seq);
        }
        let text = match (c, src) {
            (ColSrc::Orig(c), RowSrc::Orig(r)) => {
                let f = self.fields(r);
                let c = c as usize;
                if c + 1 >= f.offs.len() {
                    return String::new();
                }
                self.decode(&self.data[f.start + f.offs[c] as usize..f.start + f.offs[c + 1] as usize - 1])
            }
            (ColSrc::Orig(_), RowSrc::New(_)) => return String::new(),
            (ColSrc::Virt(v), _) => self.virt_text(v, row, src),
        };
        self.run_rules(text, row, c, 0)
    }

    /// Liest viele Zellen nacheinander, siehe `CellReader`.
    pub(super) fn reader(&self) -> CellReader<'_> {
        CellReader { v: self, row: u64::MAX, line: b"", next: 0, field: 0, pos: 0 }
    }

    pub fn virt_text(&self, v: u32, row: u64, src: RowSrc) -> String {
        let v = &self.virt[v as usize];
        if Some(row) == self.fmt.header_row {
            v.name.clone()
        } else if Some(row) == self.fmt.unit_row {
            v.unit.clone()
        } else if row >= self.fmt.data_start {
            self.format_value(v.value(src))
        } else {
            String::new()
        }
    }

    pub fn is_edited(&self, row: u64, col: usize) -> bool {
        self.row_src(row).and_then(|s| self.edits.get(&s)).is_some_and(|m| m.contains_key(&self.cell_col(row, col)))
    }

    pub fn col_name(&self, col: usize) -> String {
        let text = match (self.fmt.header_row, self.col_src(col)) {
            (Some(h), _) => self.cell(h, col).trim().to_owned(),
            (None, ColSrc::Virt(v)) => self.virt[v as usize].name.clone(),
            _ => String::new(),
        };
        if let Some(name) = self.channel(col, &text) {
            return format!("Zeit {name}");
        }
        if text.is_empty() { format!("Spalte {}", col + 1) } else { text }
    }

    /// Zeitspalte aus TwinCAT Scope: Über ihr steht nur „Name“, der Kanal steht über der Spalte rechts daneben.
    fn channel(&self, col: usize, title: &str) -> Option<String> {
        let (h, ColSrc::Orig(c)) = (self.fmt.header_row?, self.col_src(col)) else { return None };
        if title != "Name" || c % 2 == 1 {
            return None;
        }
        let at = |row: u64, c: u32| self.row_src(row).map(|r| self.cell_src(row, r, ColSrc::Orig(c)).trim().to_owned());
        let scope = (h + 1..self.fmt.data_start).any(|r| at(r, c).as_deref() == Some("SampleTime[ms]"));
        at(h, c + 1).filter(|n| scope && !n.is_empty())
    }

    pub fn col_unit(&self, col: usize) -> String {
        if let Some(u) = self.units.get(&self.col_src(col)) {
            return u.clone();
        }
        let head = self.fmt.header_row.map(|h| self.cell(h, col));
        if head.is_some_and(|t| t.trim() == "Name" && self.channel(col, "Name").is_some()) {
            return "ms".into();
        }
        self.fmt.unit_row.map_or_else(String::new, |u| {
            let u = self.cell(u, col).trim().trim_matches(|c| "[]()".contains(c)).to_owned();
            if u == "None" { String::new() } else { u }
        })
    }

    /// Datentyp einer Spalte: festgelegt oder anhand einer Stichprobe erkannt.
    pub fn kind(&self, col: usize) -> Kind {
        self.types.get(&self.col_src(col)).map(|t| t.kind).unwrap_or_else(|| self.guess_kind(col))
    }

    pub fn guess_kind(&self, col: usize) -> Kind {
        let n = self.n_data_rows();
        if n == 0 {
            return Kind::Text;
        }
        let (mut num, mut text) = (0, 0);
        let mut times = [(Kind::Time, 0), (Kind::Date, 0), (Kind::Clock, 0)];
        for i in 0..n.min(24) {
            let row = self.fmt.data_start + if n <= 24 { i } else { i * (n - 1) / 23 };
            let c = self.cell(row, col);
            let b = trim_field(c.as_bytes());
            if b.is_empty() {
            } else if parse_num(b, self.fmt.decimal).is_some() {
                num += 1;
            } else if let Some(k) = time_kind(b) {
                times.iter_mut().filter(|t| t.0 == k).for_each(|t| t.1 += 1);
            } else {
                text += 1;
            }
        }
        let time: i32 = times.iter().map(|t| t.1).sum();
        if num > 0 && num >= time && num >= text {
            Kind::Number
        } else if time > text {
            // Gemischt, z. B. „01.02.2026“ um Mitternacht neben vollen Zeitstempeln
            times.into_iter().find(|t| t.1 == time).map_or(Kind::Time, |t| t.0)
        } else {
            Kind::Text
        }
    }

    /// Wie `to_value`, mit dem eigenen Format der Spalte.
    fn read_value(&self, raw: &[u8], kind: Kind, pattern: Option<&Pattern>) -> f64 {
        let Some(t) = pattern.filter(|_| kind.is_time()) else { return self.to_value(raw, kind) };
        let v = t.parse(raw).or_else(|| if raw.is_ascii() { None } else { t.parse(self.decode(raw).as_bytes()) });
        match (v, kind, t.kind) {
            (None, ..) => f64::NAN,
            (Some(v), Kind::Date, _) => (v / 86400.0).floor() * 86400.0,
            (Some(v), Kind::Clock, Kind::Time | Kind::Date) => v.rem_euclid(86400.0),
            (Some(v), ..) => v,
        }
    }

    fn to_value(&self, raw: &[u8], kind: Kind) -> f64 {
        parse_as(raw, kind, self.fmt.decimal).unwrap_or(f64::NAN)
    }

    /// Wendet die Regel für ungültige Werte auf eine gelesene Zahl an.
    /// Eingefügte Zeilen, etwa für Kennwerte, werden nicht aufgefüllt.
    #[inline]
    fn checked(&self, src: RowSrc, c: ColSrc, kind: Kind, v: f64) -> f64 {
        match self.invalid.get(c) {
            Some(r) if !kind.is_time() => {
                let v = if r.rejects(v) { f64::NAN } else { v };
                if v.is_nan() && matches!(src, RowSrc::Orig(_)) { r.fill.unwrap_or(v) } else { v }
            }
            _ => v,
        }
    }

    /// Zahl einer Datenzelle, wie sie in Rechnungen eingeht.
    pub fn cell_number(&self, row: u64, col: usize) -> Option<f64> {
        let v = parse_num(self.cell(row, col).as_bytes(), self.fmt.decimal).unwrap_or(f64::NAN);
        let (src, c) = (self.row_src(row)?, self.cell_col(row, col));
        let v = if row < self.fmt.data_start || self.is_result(src, c) { v } else { self.checked(src, c, self.kind(col), v) };
        v.is_finite().then_some(v)
    }

    /// Steht in der Zelle eine Zahl, die als ungültig festgelegt ist?
    pub fn is_invalid(&self, row: u64, col: usize, text: &str, kind: Kind) -> bool {
        let Some(src) = self.row_src(row).filter(|_| row >= self.fmt.data_start && !kind.is_time()) else { return false };
        let c = self.cell_col(row, col);
        self.invalid.get(c).is_some_and(|r| {
            parse_num(text.as_bytes(), self.fmt.decimal).is_some_and(|v| r.rejects(v)) && !self.is_result(src, c)
        })
    }

    /// Ergebnis einer Zellformel
    fn is_result(&self, src: RowSrc, c: ColSrc) -> bool {
        self.calcs.iter().any(|k| k.target == Target::Cell(src, c))
    }

    // ---- Achsen ----------------------------------------------------------------------

    pub fn col_pos(&self, c: ColSrc) -> Option<usize> {
        (0..self.n_cols()).find(|&i| self.col_src(i) == c)
    }

    /// Beschriftung und Typ einer Achse; `None`, wenn eine Spalte fehlt.
    pub fn axis_info(&self, a: Axis) -> Option<(String, Kind)> {
        let pos: Option<Vec<usize>> = a.cols().map(|c| self.col_pos(c)).collect();
        Some(match pos?[..] {
            [] => (String::new(), Kind::Number),
            [c] => {
                let (n, u) = (self.col_name(c), self.col_unit(c));
                (if u.is_empty() { n } else { format!("{n} [{u}]") }, self.kind(c))
            }
            [d, t, ..] => (format!("{} + {}", self.col_name(d), self.col_name(t)), Kind::Time),
        })
    }

    /// Erste Datums- und Uhrzeitspalte, falls die Datei beides getrennt führt.
    pub fn date_clock(&self) -> Option<Axis> {
        let kinds: Vec<Kind> = (0..self.n_cols().min(40)).map(|c| self.kind(c)).collect();
        let d = kinds.iter().position(|k| *k == Kind::Date)?;
        // Die nächstgelegene Uhrzeit gehört am ehesten dazu.
        let t = (0..kinds.len()).filter(|&c| kinds[c] == Kind::Clock).min_by_key(|c| c.abs_diff(d))?;
        Some(Axis::Pair(self.col_src(d), self.col_src(t)))
    }

    /// Werte mehrerer Achsen und Spalten in einem Durchlauf.
    pub fn axis_values(&self, axes: &[Axis], p: &Progress) -> Option<Vec<Vec<f64>>> {
        let mut need = vec![];
        for a in axes {
            let pair = matches!(a, Axis::Pair(..));
            for (i, c) in a.cols().enumerate() {
                let c = self.col_pos(c)?;
                need.push((c, if pair { [Kind::Date, Kind::Clock][i] } else { self.kind(c) }));
            }
        }
        let mut vals = self.extract_as(&need, p)?.into_iter();
        axes.iter()
            .map(|a| match a {
                Axis::Row => Some((1..=self.n_data_rows()).map(|i| i as f64).collect()),
                Axis::Col(_) => vals.next(),
                Axis::Pair(..) => {
                    let (mut d, t) = (vals.next()?, vals.next()?);
                    d.par_iter_mut().zip(t).for_each(|(d, t)| *d += t);
                    Some(d)
                }
            })
            .collect()
    }

    // ---- Numerische Spalten --------------------------------------------------------

    /// Liest Spalten über alle Datenzeilen. Mehrere Spalten kosten nur einen Durchlauf.
    pub fn extract(&self, cols: &[usize], p: &Progress) -> Option<Vec<Vec<f64>>> {
        self.extract_as(&cols.iter().map(|&c| (c, self.kind(c))).collect::<Vec<_>>(), p)
    }

    pub fn extract_as(&self, cols: &[(usize, Kind)], p: &Progress) -> Option<Vec<Vec<f64>>> {
        let n = self.n_data_rows() as usize;
        let kinds: Vec<Kind> = cols.iter().map(|c| c.1).collect();
        let srcs: Vec<ColSrc> = cols.iter().map(|c| self.col_src(c.0)).collect();
        let pats: Vec<Option<&Pattern>> = srcs.iter().map(|c| self.types.get(c)?.pattern.as_deref()).collect();
        let k = cols.len().max(1);
        let dense = self.dense(&srcs, &kinds);
        let chunk = (1usize << 18).div_ceil(k).clamp(256, 4096);
        // Mehrere Durchläufe zählen als eine Rechnung.
        p.total.fetch_max(p.done.load(Relaxed) + n as u64, Relaxed);
        // Jeder Block wird gleich nach Spalten getrennt, solange er noch im Prozessorcache liegt.
        let blocks: Vec<Vec<f64>> = (0..n.div_ceil(chunk)).into_par_iter().map(|i| {
            if p.cancelled() {
                return vec![];
            }
            let mut out = vec![f64::NAN; chunk.min(n - i * chunk) * k];
            let first = self.fmt.data_start + (i * chunk) as u64;
            let rows = (out.len() / k) as u64;
            self.for_rows(first..first + rows, |row, src, line| {
                let o = (row - first) as usize * k;
                if let Some(d) = &dense {
                    return self.dense_row(d, row, src, line, &kinds, &pats, &mut out[o..o + k]);
                }
                self.values(row, src, line, &srcs, |j, plain| {
                    out[o + j] = match plain {
                        Some(raw) => self.checked(src, srcs[j], kinds[j], self.read_value(raw, kinds[j], pats[j])),
                        None => self.value(row, src, line, srcs[j], kinds[j], pats[j]),
                    }
                });
            });
            if k > 1 {
                let byrow = out.to_vec();
                let n = rows as usize;
                for (j, col) in out.chunks_exact_mut(n).enumerate() {
                    col.iter_mut().zip(byrow[j..].iter().step_by(k)).for_each(|(a, b)| *a = *b);
                }
            }
            p.add(rows);
            out
        }).collect();
        if p.cancelled() {
            return None;
        }
        if cols.is_empty() {
            return Some(vec![]);
        }
        let column = |j: usize| {
            let mut v = Vec::with_capacity(n);
            for block in &blocks {
                let len = block.len() / k;
                v.extend_from_slice(&block[j * len..(j + 1) * len]);
            }
            v
        };
        Some((0..k).into_par_iter().map(column).collect())
    }

    /// Gibt für jede Spalte das Feld der Zeile weiter, oder `None`, wenn es einzeln zu lesen ist.
    /// Viele Spalten teilen sich so eine einzige Zerlegung der Zeile.
    #[inline]
    fn values(&self, row: u64, src: RowSrc, line: &[u8], cols: &[ColSrc], mut f: impl FnMut(usize, Option<&[u8]>)) {
        if cols.len() < 8 {
            return (0..cols.len()).for_each(|j| f(j, None));
        }
        let edited = if self.edits.is_empty() { None } else { self.edits.get(&src) };
        let offs = split_offsets(line, self.fmt.delim);
        for (j, c) in cols.iter().enumerate() {
            match *c {
                ColSrc::Orig(_) if edited.is_some_and(|m| m.contains_key(c)) => f(j, None),
                ColSrc::Orig(i) => {
                    let i = i as usize;
                    let raw = if i + 1 < offs.len() { &line[offs[i] as usize..offs[i + 1] as usize - 1] } else { b"" };
                    if !self.rules.is_empty() && i + 1 < offs.len() && matches!(src, RowSrc::Orig(_)) && self.rule_hits(raw) {
                        f(j, Some(self.run_rules(self.decode(raw), row, *c, 0).as_bytes()));
                    } else {
                        f(j, Some(raw));
                    }
                }
                ColSrc::Virt(_) => f(j, None),
            }
        }
    }

    /// Viele aufeinanderfolgende Originalspalten, überwiegend Zahlen, lassen sich ohne Zerlegen der Zeile lesen.
    fn dense(&self, srcs: &[ColSrc], kinds: &[Kind]) -> Option<Dense> {
        let &[ColSrc::Orig(first), ..] = srcs else { return None };
        let single: Vec<usize> = (0..kinds.len()).filter(|&j| kinds[j].is_time()).collect();
        let straight = srcs.iter().enumerate().all(|(j, c)| *c == ColSrc::Orig(first + j as u32));
        (srcs.len() >= 8 && straight && single.len() * 8 <= srcs.len()).then(|| Dense { first: first as usize, single, rules: self.rule_patterns() })
    }

    #[allow(clippy::too_many_arguments)]
    fn dense_row(&self, d: &Dense, row: u64, src: RowSrc, line: &[u8], kinds: &[Kind], pats: &[Option<&Pattern>], out: &mut [f64]) {
        parse_row_f64(line, self.fmt.delim, self.fmt.decimal, d.first, out);
        let single = |j: usize, out: &mut [f64]| out[j] = self.value(row, src, line, ColSrc::Orig((d.first + j) as u32), kinds[j], pats[j]);
        if !self.invalid.of.is_empty() {
            for (j, v) in out.iter_mut().enumerate() {
                *v = self.checked(src, ColSrc::Orig((d.first + j) as u32), kinds[j], *v);
            }
        }
        d.single.iter().for_each(|&j| single(j, out));
        self.patch(d.rules.as_ref(), src, line, d.first..d.first + out.len(), |i| single(i - d.first, out));
    }

    /// Nennt die Spalten einer Zeile, die eine Ersetzung oder eine Eingabe verändert haben könnte.
    fn patch(&self, rules: Option<&Patterns>, src: RowSrc, line: &[u8], cols: Range<usize>, mut f: impl FnMut(usize)) {
        if !self.rules.is_empty() {
            match rules {
                Some(p) if !p.any(line) => {}
                Some(p) => {
                    let mut hit = vec![];
                    p.fields(line, &split_offsets(line, self.fmt.delim), &mut hit);
                    hit.into_iter().filter(|i| cols.contains(i)).for_each(&mut f);
                }
                None => cols.clone().for_each(&mut f),
            }
        }
        if let Some(m) = if self.edits.is_empty() { None } else { self.edits.get(&src) } {
            for c in m.keys() {
                if let ColSrc::Orig(i) = *c
                    && cols.contains(&(i as usize))
                {
                    f(i as usize);
                }
            }
        }
    }

    /// Verrechnet alle Werte der Spalten in einem Durchlauf, ohne sie im Speicher zu halten.
    /// `T` sammelt eine Spalte über einen Block; die Blöcke werden in ihrer Reihenfolge verbunden.
    pub fn fold<T: Default + Clone + Send>(
        &self,
        cols: &[usize],
        p: &Progress,
        add: impl Fn(&mut T, f64) + Sync,
        join: impl Fn(&mut T, T),
    ) -> Option<Vec<T>> {
        let n = self.n_data_rows();
        let kinds: Vec<Kind> = cols.iter().map(|&c| self.kind(c)).collect();
        let srcs: Vec<ColSrc> = cols.iter().map(|&c| self.col_src(c)).collect();
        let pats: Vec<Option<&Pattern>> = srcs.iter().map(|c| self.types.get(c)?.pattern.as_deref()).collect();
        p.total.fetch_max(p.done.load(Relaxed) + n, Relaxed);
        let block = (1u64 << 22).div_ceil(cols.len().max(1) as u64).clamp(1024, 65536);
        let blocks: Vec<u64> = (0..n.div_ceil(block)).collect();
        let mut out = vec![T::default(); cols.len()];
        let dense = self.dense(&srcs, &kinds);
        for some in blocks.chunks(rayon::current_num_threads() * 4) {
            let parts: Vec<Vec<T>> = some
                .par_iter()
                .map(|b| {
                    let mut acc = vec![T::default(); cols.len()];
                    if p.cancelled() {
                        return acc;
                    }
                    let rows = b * block..((b + 1) * block).min(n);
                    let mut vals = vec![f64::NAN; if dense.is_some() { cols.len() } else { 0 }];
                    self.for_rows(self.fmt.data_start + rows.start..self.fmt.data_start + rows.end, |row, src, line| {
                        if let Some(d) = &dense {
                            self.dense_row(d, row, src, line, &kinds, &pats, &mut vals);
                            return acc.iter_mut().zip(&vals).for_each(|(a, v)| add(a, *v));
                        }
                        self.values(row, src, line, &srcs, |j, plain| {
                            let v = match plain {
                                Some(raw) => self.checked(src, srcs[j], kinds[j], self.read_value(raw, kinds[j], pats[j])),
                                None => self.value(row, src, line, srcs[j], kinds[j], pats[j]),
                            };
                            add(&mut acc[j], v);
                        });
                    });
                    p.add(rows.end - rows.start);
                    acc
                })
                .collect();
            if p.cancelled() {
                return None;
            }
            parts.into_iter().for_each(|part| out.iter_mut().zip(part).for_each(|(a, b)| join(a, b)));
        }
        Some(out)
    }

    /// Läuft über logische Zeilen; eingefügte Zeilen haben keine Originalbytes.
    pub fn for_rows(&self, r: Range<u64>, mut f: impl FnMut(u64, RowSrc, &[u8])) {
        for (log, piece) in self.pieces(r) {
            if piece.new {
                for i in 0..piece.len {
                    f(log + i, RowSrc::New((piece.start + i) as u32), b"");
                }
            } else {
                self.scan_orig(piece.start..piece.start + piece.len, |o, line| {
                    f(log + o - piece.start, RowSrc::Orig(o), line)
                });
            }
        }
    }

    #[inline]
    fn value(&self, row: u64, src: RowSrc, line: &[u8], c: ColSrc, kind: Kind, pat: Option<&Pattern>) -> f64 {
        if !self.edits.is_empty() && self.edits.get(&src).is_some_and(|m| m.contains_key(&c)) {
            let v = self.read_value(self.cell_src(row, src, c).as_bytes(), kind, pat);
            // Ergebnisse von Formeln gelten immer.
            return if self.invalid.get(c).is_none() || self.is_result(src, c) { v } else { self.checked(src, c, kind, v) };
        }
        match c {
            ColSrc::Virt(v) if self.rules.is_empty() => self.virt[v as usize].value(src),
            ColSrc::Virt(v) => {
                let t = self.run_rules(self.virt_text(v, row, src), row, c, 0);
                self.read_value(t.as_bytes(), kind, pat)
            }
            ColSrc::Orig(i) => {
                // Fehlende Felder sind keine Zellen; auf sie wirkt keine Ersetzung.
                let Some(raw) = nth_field(line, self.fmt.delim, i as usize).filter(|_| matches!(src, RowSrc::Orig(_))) else { return self.checked(src, c, kind, f64::NAN) };
                let v = if self.rules.is_empty() || !self.rule_hits(raw) {
                    self.read_value(raw, kind, pat)
                } else {
                    self.read_value(self.run_rules(self.decode(raw), row, c, 0).as_bytes(), kind, pat)
                };
                self.checked(src, c, kind, v)
            }
        }
    }

    /// Werte eines Zellbereichs, zeilenweise.
    pub fn cell_values(&self, rows: Range<u64>, cols: Range<usize>) -> Vec<f64> {
        let w = cols.len().max(1);
        let kinds: Vec<Kind> = cols.clone().map(|c| self.kind(c)).map(|k| if k == Kind::Text { Kind::Number } else { k }).collect();
        let mut out = vec![f64::NAN; (rows.end - rows.start) as usize * w];
        out.par_chunks_mut(4096 * w).enumerate().for_each(|(i, out)| {
            let first = rows.start + i as u64 * 4096;
            self.for_rows(first..first + (out.len() / w) as u64, |row, src, line| {
                for (k, c) in cols.clone().enumerate() {
                    out[(row - first) as usize * w + k] = if row < self.fmt.data_start {
                        super::calc::loose_value(self.cell(row, c).as_bytes(), self.fmt.decimal)
                    } else {
                        let s = self.col_src(c);
                        self.value(row, src, line, s, kinds[k], self.types.get(&s).and_then(|t| t.pattern.as_deref()))
                    };
                }
            });
        });
        out
    }

    /// Setzt einen Zelltext, auf den keine Ersetzungsregel mehr wirkt.
    pub fn put_edit(&mut self, r: RowSrc, c: ColSrc, text: String) {
        let seq = self.rules.len() as u32;
        Arc::make_mut(&mut self.edits).entry(r).or_default().insert(c, Edit { text, seq });
    }

    /// Eine Datenzeile als f32 für Heatmap und 3D.
    pub fn row_f32(&self, row: u64, src: RowSrc, line: &[u8], cols: Range<usize>, out: &mut [f32]) {
        let Some(list) = &self.cols else { return self.run_f32(row, src, line, cols.start, out) };
        // Nach dem Löschen oder Einfügen einzelner Spalten bleiben lange Folgen von Originalspalten übrig.
        let next = |a: &ColSrc, b: &ColSrc| matches!((a, b), (ColSrc::Orig(a), ColSrc::Orig(b)) if a + 1 == *b);
        if let Some(list) = list.get(cols.clone()).filter(|l| l.chunk_by(next).nth(MAX_RUNS).is_none()) {
            let mut out = out;
            for run in list.chunk_by(next) {
                let (part, rest) = out.split_at_mut(run.len());
                match run[0] {
                    ColSrc::Orig(i) => self.run_f32(row, src, line, i as usize, part),
                    c => part[0] = self.value(row, src, line, c, Kind::Number, None) as f32,
                }
                out = rest;
            }
            return;
        }
        let offs = split_offsets(line, self.fmt.delim);
        for (o, col) in out.iter_mut().zip(cols) {
            let c = self.col_src(col);
            let plain = self.edits.is_empty() || !self.edits.get(&src).is_some_and(|m| m.contains_key(&c));
            *o = match c {
                ColSrc::Orig(i) if plain => {
                    let i = i as usize;
                    let raw = if i + 1 < offs.len() { &line[offs[i] as usize..offs[i + 1] as usize - 1] } else { b"" };
                    let v = if !self.rules.is_empty() && i + 1 < offs.len() && matches!(src, RowSrc::Orig(_)) && self.rule_hits(raw) {
                        self.to_value(self.run_rules(self.decode(raw), row, c, 0).as_bytes(), Kind::Number)
                    } else {
                        self.to_value(raw, Kind::Number)
                    };
                    self.checked(src, c, Kind::Number, v) as f32
                }
                _ => self.value(row, src, line, c, Kind::Number, None) as f32,
            };
        }
    }

    /// Aufeinanderfolgende Originalspalten ab `start`, ohne die Zeile vorher zu zerlegen
    fn run_f32(&self, row: u64, src: RowSrc, line: &[u8], start: usize, out: &mut [f32]) {
        parse_row_f32(line, self.fmt.delim, self.fmt.decimal, start, out);
        if !self.invalid.of.is_empty() {
            let fill = matches!(src, RowSrc::Orig(_));
            for (i, x) in out.iter_mut().enumerate() {
                let Some(r) = self.invalid.get(ColSrc::Orig((start + i) as u32)) else { continue };
                if x.is_nan() || r.rejects_f32(*x) {
                    *x = r.fill.filter(|_| fill).map_or(f32::NAN, |v| v as f32);
                }
            }
        }
        if !self.rules.is_empty() || !self.edits.is_empty() {
            let rules = if self.rules.is_empty() { None } else { self.rule_patterns() };
            self.patch(rules.as_ref(), src, line, start..start + out.len(), |i| {
                out[i - start] = self.value(row, src, line, ColSrc::Orig(i as u32), Kind::Number, None) as f32;
            });
        }
    }

    // ---- Suche ---------------------------------------------------------------------

    /// Nächster Treffer ab (row, col) einschließlich, zeilenweise vorwärts.
    pub fn find(&self, needle: &str, case: bool, from: (u64, usize), p: &Progress) -> Option<(u64, usize)> {
        if needle.is_empty() {
            return None;
        }
        let n = self.n_rows();
        let low = needle.to_ascii_lowercase();
        let hit = |t: &str| if case { t.contains(needle) } else { t.to_ascii_lowercase().contains(&low) };
        // Der sichtbare Text enthält den Suchtext nur, wenn er schon in der Datei steht oder eine Ersetzung
        // die Zelle verändert hat. Dann steht dort wenigstens deren Suchtext.
        let odd = self.odd_rules();
        let texts = std::iter::once(needle).chain(self.rules.iter().map(|r| r.find.as_str()).filter(|_| !odd));
        let pats = Patterns::new(texts, self.fmt.enc);
        let cols = self.n_cols();
        let place: Option<HashMap<u32, usize>> = self.cols.as_ref().map(|l| {
            l.iter().enumerate().filter_map(|(k, c)| if let ColSrc::Orig(i) = c { Some((*i, k)) } else { None }).collect()
        });
        let virt: Vec<usize> = (0..cols).filter(|&c| matches!(self.col_src(c), ColSrc::Virt(_))).collect();
        p.total.store(n - from.0.min(n), Relaxed);
        let block = 1024u64;
        let mut start = from.0;
        while start < n && !p.cancelled() {
            let blocks: Vec<u64> =
                (0..rayon::current_num_threads() as u64 * 4).map(|i| start + i * block).filter(|&b| b < n).collect();
            let found = blocks.par_iter().find_map_first(|&b| {
                let mut res = None;
                let mut fields = vec![];
                for (log, piece) in self.pieces(b..(b + block).min(n)) {
                    let full = odd || piece.new;
                    if !full && virt.is_empty() {
                        // Ohne Vorkommen in den Bytes entfällt schon das Zerlegen in Zeilen.
                        let bytes = &self.data[self.orig_start(piece.start)..self.orig_start(piece.start + piece.len)];
                        if !pats.any(bytes) && (self.edits.is_empty() || (0..piece.len).all(|i| !self.edits.contains_key(&RowSrc::Orig(piece.start + i)))) {
                            continue;
                        }
                    }
                    self.for_rows(log..log + piece.len, |row, src, line| {
                        if res.is_some() || p.cancelled() {
                            return;
                        }
                        let c0 = if row == from.0 { from.1 } else { 0 };
                        if full || self.edits.contains_key(&src) {
                            let offs = split_offsets(line, self.fmt.delim);
                            res = (c0..cols).find(|&c| hit(&self.cell_in(row, src, self.cell_col(row, c), line, &offs))).map(|c| (row, c));
                            return;
                        }
                        let meta = row < self.fmt.table_top();
                        let own = if meta { &[][..] } else { &virt[..] };
                        let any = pats.any(line);
                        if !any && own.is_empty() {
                            return;
                        }
                        let offs = if any { split_offsets(line, self.fmt.delim) } else { vec![0] };
                        fields.clear();
                        if any {
                            pats.fields(line, &offs, &mut fields);
                        }
                        let seen = fields.iter().filter_map(|&i| if meta { Some(i) } else { place.as_ref().map_or(Some(i), |m| m.get(&(i as u32)).copied()) });
                        let test = |c: &usize| *c >= c0 && *c < cols && hit(&self.cell_in(row, src, self.cell_col(row, *c), line, &offs));
                        res = seen.chain(own.iter().copied()).filter(test).min().map(|c| (row, c));
                    });
                    if res.is_some() {
                        break;
                    }
                }
                p.add((b + block).min(n) - b);
                res
            });
            if found.is_some() {
                return found;
            }
            start += blocks.len() as u64 * block;
        }
        None
    }

    /// Zelltext aus einer schon zerlegten Zeile
    fn cell_in(&self, row: u64, src: RowSrc, c: ColSrc, line: &[u8], offs: &[u32]) -> String {
        match c {
            ColSrc::Orig(i) if !self.edits.get(&src).is_some_and(|m| m.contains_key(&c)) => {
                let i = i as usize;
                let raw = if i + 1 < offs.len() { &line[offs[i] as usize..offs[i + 1] as usize - 1] } else { &b""[..] };
                // Fehlende Felder sind keine Zellen; auf sie wirkt keine Regel.
                if i + 1 < offs.len() && matches!(src, RowSrc::Orig(_)) { self.run_rules(self.decode(raw), row, c, 0) } else { String::new() }
            }
            _ => self.cell_src(row, src, c),
        }
    }

    /// Gibt es Regeln, deren Treffer sich nicht an den Rohbytes erkennen lassen?
    fn odd_rules(&self) -> bool {
        self.rules.iter().any(|r| r.find.is_empty() && r.whole_cell)
    }

    /// Suchtexte der Regeln, oder `None`, wenn jede Zelle einzeln zu prüfen ist
    pub(super) fn rule_patterns(&self) -> Option<Patterns> {
        (!self.odd_rules()).then(|| Patterns::new(self.rules.iter().map(|r| r.find.as_str()), self.fmt.enc))
    }

    /// Könnte eine Ersetzung dieses Feld verändern?
    #[inline]
    pub(super) fn rule_hits(&self, raw: &[u8]) -> bool {
        self.rules.iter().any(|r| {
            if r.find.is_empty() {
                return r.whole_cell && (raw.is_empty() || raw == b"\"\"");
            }
            !r.find.is_ascii() || r.find.contains('"') || in_field(raw, r.find.as_bytes())
        })
    }

    /// Feldanfänge einer Originalzeile für das Speichern.
    pub(super) fn raw_fields<'a>(&self, line: &'a [u8]) -> Vec<&'a [u8]> {
        let offs = parse::split_offsets(line, self.fmt.delim);
        offs.windows(2).map(|w| &line[w[0] as usize..w[1] as usize - 1]).collect()
    }
}
