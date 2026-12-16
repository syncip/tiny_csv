//! Streamendes Speichern und Exportieren.

use super::detect::{Enc, encode};
use super::job::Progress;
use super::parse::parse_num;
use super::scan::Patterns;
use super::view::{ColSrc, RowSrc, View};
use rayon::prelude::*;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

/// Dateiformat beim Exportieren
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Out {
    #[default]
    Csv,
    Parquet,
    Xlsx,
}

impl Out {
    pub fn name(self) -> &'static str {
        match self {
            Out::Csv => "CSV",
            Out::Parquet => "Parquet",
            Out::Xlsx => "Excel-Mappe (xlsx)",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Out::Csv => "csv",
            Out::Parquet => "parquet",
            Out::Xlsx => "xlsx",
        }
    }
}

#[derive(Clone, Debug)]
pub struct SaveOpts {
    pub out: Out,
    pub delim: u8,
    pub decimal: u8,
    pub enc: Enc,
    pub bom: bool,
    /// Metadaten vor der Tabelle mitschreiben.
    pub meta: bool,
    /// Datenzeilen (logisch, ab Datenbeginn gezählt); `None` = alle.
    pub rows: Option<Range<u64>>,
    /// Nur jede n-te Datenzeile.
    pub step: u64,
    pub cols: Option<Range<usize>>,
}

impl SaveOpts {
    pub fn like(v: &View) -> Self {
        Self {
            out: Out::Csv,
            delim: v.fmt.delim,
            decimal: v.fmt.decimal,
            enc: v.fmt.enc,
            bom: v.fmt.bom,
            meta: true,
            rows: None,
            step: 1,
            cols: None,
        }
    }
}

struct Writer<'a> {
    v: &'a View,
    o: &'a SaveOpts,
    same_dialect: bool,
    /// Zeilen ohne Einzeländerung dürfen unverändert kopiert werden.
    verbatim: bool,
    /// Suchtexte der Ersetzungen; `None` heißt, dass jede Zelle einzeln zu prüfen ist.
    rules: Option<Patterns>,
}

impl Writer<'_> {
    fn text(&self, s: &str, out: &mut Vec<u8>) {
        if s.contains([self.o.delim as char, '"', '\n', '\r']) {
            encode(&format!("\"{}\"", s.replace('"', "\"\"")), self.o.enc, out);
        } else {
            encode(s, self.o.enc, out);
        }
    }

    /// Stellt den Dezimaltrenner von Zahlen um; Text bleibt unverändert.
    fn converted(&self, s: &str, out: &mut Vec<u8>) {
        let (from, to) = (self.v.fmt.decimal as char, self.o.decimal as char);
        if s.contains([from, to]) && parse_num(s.as_bytes(), self.v.fmt.decimal).is_some() {
            let t: String = s.chars().filter(|&c| c != to).map(|c| if c == from { to } else { c }).collect();
            self.text(&t, out);
        } else {
            self.text(s, out);
        }
    }

    fn row(&self, row: u64, src: RowSrc, line: &[u8], out: &mut Vec<u8>) {
        let v = self.v;
        let is_orig = matches!(src, RowSrc::Orig(_));
        let edited = v.edits.get(&src);
        let has_edit = |c: &ColSrc| edited.is_some_and(|m| m.contains_key(c));
        let eol: &[u8] = if v.fmt.crlf { b"\r\n" } else { b"\n" };
        let table = row >= v.fmt.table_top();
        let rules = !v.rules.is_empty() && row >= v.fmt.data_start;
        if edited.is_none() && is_orig && (!table && self.same_dialect || self.verbatim && (!rules || self.rules.as_ref().is_some_and(|r| !r.any(line)))) {
            out.extend_from_slice(line);
            out.extend_from_slice(eol);
            return;
        }
        let raw = v.raw_fields(line);
        let field = |i: u32| raw.get(i as usize).copied().unwrap_or(b"");
        let mut cols: Vec<ColSrc> = match &v.cols {
            Some(l) if table => {
                let extra = (v.cols_base..raw.len()).map(|i| ColSrc::Orig(i as u32));
                l.iter().copied().chain(extra).collect()
            }
            _ => {
                let n = if is_orig { raw.len() } else { v.n_cols() };
                let last = edited.into_iter().flat_map(|m| m.keys()).filter_map(|c| match c {
                    ColSrc::Orig(i) => Some(*i as usize + 1),
                    ColSrc::Virt(_) => None,
                });
                (0..n.max(last.max().unwrap_or(0)) as u32).map(ColSrc::Orig).collect()
            }
        };
        if let (true, Some(r)) = (table, &self.o.cols) {
            let n = cols.len();
            cols = cols[r.start.min(n)..r.end.clamp(r.start.min(n), n)].to_vec();
        }
        if table && v.cols.is_some() && is_orig {
            // Kurze Zeilen kurz lassen.
            while let Some(c @ ColSrc::Orig(i)) = cols.last() {
                if (*i as usize) < raw.len() || has_edit(c) {
                    break;
                }
                cols.pop();
            }
        }
        for (k, &c) in cols.iter().enumerate() {
            if k > 0 {
                out.push(self.o.delim);
            }
            // Was eine Regel nicht verändern kann, bleibt Byte für Byte, wie es ist.
            let touched = has_edit(&c) || rules && if let ColSrc::Orig(i) = c { v.rule_hits(field(i)) } else { true };
            let s = match c {
                ColSrc::Orig(i) if !touched && self.same_dialect => {
                    out.extend_from_slice(field(i));
                    continue;
                }
                ColSrc::Orig(i) if !touched => v.decode(field(i)),
                ColSrc::Virt(i) if !touched => v.virt_text(i, row, src),
                _ => v.cell_src(row, src, c),
            };
            if self.o.decimal != v.fmt.decimal {
                self.converted(&s, out);
            } else {
                self.text(&s, out);
            }
        }
        out.extend_from_slice(eol);
    }
}

pub fn write(v: &View, o: &SaveOpts, w: &mut impl Write, p: &Progress) -> io::Result<()> {
    let same_dialect = o.delim == v.fmt.delim && o.decimal == v.fmt.decimal && o.enc == v.fmt.enc;
    let verbatim = same_dialect && v.cols.is_none() && o.cols.is_none();
    let wr = Writer { v, o, same_dialect, verbatim, rules: v.rule_patterns() };
    if o.bom && o.enc == Enc::Utf8 {
        w.write_all(&[0xEF, 0xBB, 0xBF])?;
    }
    let n = v.n_rows();
    let start = v.fmt.data_start.min(n);
    let data = o.rows.as_ref().map_or(start..n, |r| (start + r.start).min(n)..(start.saturating_add(r.end)).min(n));
    let head = if o.meta { 0 } else { v.fmt.table_top().min(n) }..start;
    let step = o.step.max(1);
    p.total.store(data.end.saturating_sub(data.start), Relaxed);
    // Zeilen je Block so wählen, dass ein Block etwa 4 MB umfasst.
    let avg = (v.data.len() as u64 / v.index.rows().max(1)).max(1);
    let block = ((4 << 20) / avg).clamp(16, 65536);
    for (range, step) in [(head, 1), (data, step)] {
        let mut pos = range.start;
        while pos < range.end {
            if p.cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Abgebrochen"));
            }
            let blocks: Vec<u64> = (0..rayon::current_num_threads() as u64 * 2)
                .map(|i| pos + i * block)
                .filter(|&b| b < range.end)
                .collect();
            let parts: Vec<Vec<u8>> = blocks
                .par_iter()
                .map(|&b| {
                    let mut out = Vec::with_capacity(5 << 20);
                    v.for_rows(b..(b + block).min(range.end), |row, src, line| {
                        if (row - range.start) % step == 0 {
                            wr.row(row, src, line, &mut out);
                        }
                    });
                    out
                })
                .collect();
            for part in &parts {
                w.write_all(part)?;
            }
            let next = (pos + blocks.len() as u64 * block).min(range.end);
            p.add(next - pos);
            pos = next;
        }
    }
    Ok(())
}

fn sibling(path: &Path, ext: &str) -> PathBuf {
    let mut n = path.file_name().unwrap_or_default().to_owned();
    n.push(ext);
    path.with_file_name(n)
}

/// Schreibt in eine Nebendatei und tauscht sie erst nach Erfolg gegen das Ziel.
/// Ist das Original noch geöffnet, bleibt es als zurückgegebene Sicherung liegen.
pub fn save(v: &View, path: &Path, o: &SaveOpts, p: &Progress) -> io::Result<Option<PathBuf>> {
    let tmp = sibling(path, ".tinycsv-neu");
    let bak = sibling(path, ".tinycsv-alt");
    let written = fs::File::create(&tmp).and_then(|f| {
        let mut w = BufWriter::with_capacity(1 << 20, f);
        match o.out {
            Out::Csv => write(v, o, &mut w, p)?,
            Out::Parquet => super::export::parquet(v, o, &mut w, p)?,
            Out::Xlsx => super::export::xlsx(v, o, &mut w, p)?,
        }
        w.into_inner().map_err(|e| e.into_error())?.sync_all()
    });
    let swapped = written.and_then(|()| {
        if !path.exists() {
            return fs::rename(&tmp, path).map(|()| None);
        }
        if bak.exists() {
            fs::remove_file(&bak)?;
        }
        fs::rename(path, &bak)?;
        if let Err(e) = fs::rename(&tmp, path) {
            fs::rename(&bak, path)?;
            return Err(e);
        }
        Ok(fs::remove_file(&bak).is_err().then(|| bak.clone()))
    });
    if swapped.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    swapped
}
