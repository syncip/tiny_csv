//! Spalten mit Werten eines Typs und ihre Ausgabe als Text

use super::{CANCELLED, DECIMAL, DELIM, Part, Sink, err, fixed};
use crate::core::doc::Shape;
use crate::core::job::Progress;
use crate::core::parse::civil_from_days;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::sync::atomic::Ordering::Relaxed;

/// Zahlentyp in einer Datei
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Num {
    I8,
    U8,
    I16,
    U16,
    I24,
    U24,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Val {
    Int(i128),
    F32(f32),
    F64(f64),
}

impl Num {
    pub const ALL: [Num; 12] =
        [Num::I8, Num::U8, Num::I16, Num::U16, Num::I24, Num::U24, Num::I32, Num::U32, Num::I64, Num::U64, Num::F32, Num::F64];

    pub fn size(self) -> usize {
        match self {
            Num::I8 | Num::U8 => 1,
            Num::I16 | Num::U16 => 2,
            Num::I24 | Num::U24 => 3,
            Num::I32 | Num::U32 | Num::F32 => 4,
            Num::I64 | Num::U64 | Num::F64 => 8,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Num::I8 => "int8",
            Num::U8 => "uint8",
            Num::I16 => "int16",
            Num::U16 => "uint16",
            Num::I24 => "int24",
            Num::U24 => "uint24",
            Num::I32 => "int32",
            Num::U32 => "uint32",
            Num::I64 => "int64",
            Num::U64 => "uint64",
            Num::F32 => "float32",
            Num::F64 => "float64",
        }
    }

    /// Liest den Wert am Anfang von `b`.
    #[inline]
    pub fn read(self, b: &[u8], big: bool) -> Val {
        macro_rules! get {
            ($t:ty) => {{
                let a = b[..size_of::<$t>()].try_into().unwrap();
                if big { <$t>::from_be_bytes(a) } else { <$t>::from_le_bytes(a) }
            }};
        }
        let three = || if big { [0, b[0], b[1], b[2]] } else { [0, b[2], b[1], b[0]] };
        Val::Int(match self {
            Num::I8 => b[0] as i8 as i128,
            Num::U8 => b[0] as i128,
            Num::I16 => get!(i16) as i128,
            Num::U16 => get!(u16) as i128,
            // Nach oben geschoben und zurück, damit das Vorzeichen mitkommt
            Num::I24 => ((u32::from_be_bytes(three()) << 8) as i32 >> 8) as i128,
            Num::U24 => u32::from_be_bytes(three()) as i128,
            Num::I32 => get!(i32) as i128,
            Num::U32 => get!(u32) as i128,
            Num::I64 => get!(i64) as i128,
            Num::U64 => get!(u64) as i128,
            Num::F32 => return Val::F32(get!(f32)),
            Num::F64 => return Val::F64(get!(f64)),
        })
    }
}

impl Val {
    pub fn f64(self) -> f64 {
        match self {
            Val::Int(i) => i as f64,
            Val::F32(v) => v as f64,
            Val::F64(v) => v,
        }
    }

    /// Kürzeste Schreibweise, die genau diesen Wert ergibt
    pub fn put(self, out: &mut Vec<u8>) {
        match self {
            Val::Int(i) => out.extend_from_slice(itoa::Buffer::new().format(i).as_bytes()),
            Val::F32(v) if v.is_finite() => short(zmij::Buffer::new().format_finite(v), out),
            Val::F64(v) if v.is_finite() => short(zmij::Buffer::new().format_finite(v), out),
            Val::F32(_) | Val::F64(_) => {
                let v = self.f64();
                out.extend_from_slice(if v.is_nan() { b"NaN" } else if v > 0.0 { b"inf" } else { b"-inf" });
            }
        }
    }
}

fn short(s: &str, out: &mut Vec<u8>) {
    let s = s.strip_suffix(".0").unwrap_or(s);
    out.extend(s.bytes().map(|b| if b == b'.' { DECIMAL } else { b }));
}

/// `v` / 10^`scale`, ohne Rundung und ohne Nullen am Ende
pub fn decimal(v: i128, scale: u32, out: &mut Vec<u8>) {
    let mut buf = itoa::Buffer::new();
    let digits = buf.format(v.unsigned_abs());
    if v < 0 {
        out.push(b'-');
    }
    let scale = scale as usize;
    let whole = digits.len().saturating_sub(scale);
    out.extend_from_slice(if whole == 0 { b"0" } else { &digits.as_bytes()[..whole] });
    let frac = digits[whole..].trim_end_matches('0');
    if !frac.is_empty() {
        out.push(DECIMAL);
        out.resize(out.len() + scale.saturating_sub(digits.len()), b'0');
        out.extend_from_slice(frac.as_bytes());
    }
}

/// Tage seit 1970 als Datum
pub fn date(days: i64, out: &mut Vec<u8>) {
    let (y, m, d) = civil_from_days(days);
    let _ = write!(out, "{y:04}-{m:02}-{d:02}");
}

/// Ticks seit Mitternacht als Uhrzeit, Nachkommastellen nur soweit nötig
pub fn clock(ticks: i64, per: i64, out: &mut Vec<u8>) {
    let (s, f) = (ticks.div_euclid(per), ticks.rem_euclid(per));
    let _ = write!(out, "{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60);
    if f != 0 {
        let (mut f, mut n) = (f, per.ilog10() as usize);
        while n > 3 && f % 10 == 0 {
            (f, n) = (f / 10, n - 1);
        }
        // Immer volle Tausendstel, Millionstel …
        while n % 3 != 0 {
            (f, n) = (f * 10, n + 1);
        }
        let _ = write!(out, ".{f:0n$}");
    }
}

/// Ticks seit 1970 als Datum mit Uhrzeit
pub fn stamp(ticks: i64, per: i64, out: &mut Vec<u8>) {
    let day = 86_400 * per;
    date(ticks.div_euclid(day), out);
    out.push(b' ');
    clock(ticks.rem_euclid(day), per, out);
}

pub fn text(s: &str, out: &mut Vec<u8>) {
    // Ein Umbruch in einer Zelle zerrisse die Zeile.
    let clean = |b: u8| if matches!(b, b'\n' | b'\r') { b' ' } else { b };
    if s.bytes().any(|b| b == DELIM || b == b'"') {
        out.push(b'"');
        for b in s.bytes() {
            out.push(clean(b));
            if b == b'"' {
                out.push(b'"');
            }
        }
        out.push(b'"');
    } else {
        out.extend(s.bytes().map(clean));
    }
}

/// Bedeutung der Zahlen
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Show {
    Number,
    /// Teiler je Sekunde
    Time(i64),
    Clock(i64),
    Date,
    Decimal(u32),
}

#[derive(Clone, Debug)]
pub enum Cells {
    Num { num: Num, big: bool, bytes: Vec<u8>, show: Show },
    Wide(Vec<i128>, u32),
    Text(Vec<String>),
}

/// Eine oder mehrere Spalten aus einem Feld
#[derive(Clone, Debug)]
pub struct Matrix {
    pub name: String,
    pub cells: Cells,
    pub rows: usize,
    pub cols: usize,
    /// Zeilenweise abgelegt statt spaltenweise
    pub by_row: bool,
    /// Vorhandene Werte; `None`: alle
    pub valid: Option<Vec<bool>>,
}

impl Matrix {
    pub fn column(name: String, cells: Cells, rows: usize, valid: Option<Vec<bool>>) -> Self {
        Self { name, cells, rows, cols: 1, by_row: false, valid }
    }

    fn put(&self, r: usize, c: usize, out: &mut Vec<u8>) {
        let i = if self.by_row { r * self.cols + c } else { c * self.rows + r };
        if self.valid.as_ref().is_some_and(|v| !v[i]) {
            return;
        }
        match &self.cells {
            Cells::Text(t) => text(&t[i], out),
            Cells::Wide(v, scale) => decimal(v[i], *scale, out),
            Cells::Num { num, big, bytes, show } => {
                let v = num.read(&bytes[i * num.size()..], *big);
                match (show, v) {
                    (Show::Time(per), Val::Int(i)) => stamp(i as i64, *per, out),
                    (Show::Clock(per), Val::Int(i)) => clock(i as i64, *per, out),
                    (Show::Date, Val::Int(i)) => date(i as i64, out),
                    (Show::Decimal(s), Val::Int(i)) => decimal(i, *s, out),
                    _ => v.put(out),
                }
            }
        }
    }
}

/// Schreibt `n` Zeilen, parallel in Blöcken und in der richtigen Reihenfolge.
pub fn rows(sink: &mut Sink, n: usize, cells_per_row: usize, p: &Progress, f: impl Fn(usize, &mut Vec<u8>) + Sync) -> Result<(), String> {
    let block = (65_536 / cells_per_row.max(1)).clamp(1, 16_384);
    let blocks: Vec<usize> = (0..n.div_ceil(block)).collect();
    for group in blocks.chunks(rayon::current_num_threads() * 4) {
        if p.cancelled() {
            return Err(CANCELLED.into());
        }
        let texts: Vec<Vec<u8>> = group
            .par_iter()
            .map(|b| {
                let mut out = Vec::with_capacity(block * cells_per_row * 8);
                for r in b * block..((b + 1) * block).min(n) {
                    f(r, &mut out);
                    out.push(b'\n');
                }
                out
            })
            .collect();
        for t in &texts {
            sink.write_all(t).map_err(err)?;
        }
        p.add((group.len() * block) as u64);
    }
    Ok(())
}

pub fn header(sink: &mut Sink, names: &[String]) -> Result<(), String> {
    let mut out = vec![];
    for (i, n) in names.iter().enumerate() {
        if i > 0 {
            out.push(DELIM);
        }
        text(n, &mut out);
    }
    out.push(b'\n');
    sink.write_all(&out).map_err(err)
}

pub fn body(sink: &mut Sink, list: &[Matrix], n: usize, p: &Progress) -> Result<(), String> {
    let width = list.iter().map(|m| m.cols).sum();
    rows(sink, n, width, p, |r, out| {
        let mut first = true;
        for m in list {
            for c in 0..m.cols {
                if !std::mem::take(&mut first) {
                    out.push(DELIM);
                }
                m.put(r, c, out);
            }
        }
    })
}

pub fn numbered(name: &str, n: usize) -> impl Iterator<Item = String> + '_ {
    (1..=n).map(move |i| if n == 1 { name.to_owned() } else { format!("{name}_{i}") })
}

// ---- Variablen aus MATLAB und HDF5 ---------------------------------------------------

/// Zahlenfeld beliebiger Dimension. Ohne Laden bleiben die Bytes leer.
#[derive(Clone, Debug)]
pub struct Array {
    pub dims: Vec<usize>,
    pub num: Num,
    pub big: bool,
    pub class: String,
    /// Die letzte Dimension läuft am schnellsten, wie in HDF5 üblich.
    pub by_row: bool,
    pub re: Vec<u8>,
    pub im: Option<Vec<u8>>,
}

#[derive(Clone, Debug)]
pub enum Node {
    Num(Array),
    Text(Vec<String>),
    Cell(Vec<usize>, Vec<Node>),
    /// Felder und je Feld die Werte aller Elemente
    Struct(Vec<usize>, Vec<(String, Vec<Node>)>),
    Other(String),
}

pub struct Var {
    pub part: Part,
    list: Vec<Matrix>,
}

fn size_of_dims(d: &[usize]) -> String {
    d.iter().map(usize::to_string).collect::<Vec<_>>().join(" × ")
}

impl Node {
    /// Ein einzelner Wert, der in eine Zelle passt
    fn single(&self) -> bool {
        match self {
            Node::Num(a) => a.im.is_none() && a.dims.iter().product::<usize>() <= 1,
            Node::Text(t) => t.len() <= 1,
            _ => false,
        }
    }

    fn cell(&self) -> String {
        match self {
            Node::Num(a) if a.re.len() >= a.num.size() => {
                let mut out = vec![];
                a.num.read(&a.re, a.big).put(&mut out);
                String::from_utf8(out).unwrap_or_default()
            }
            Node::Text(t) => t.first().cloned().unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// Zerlegt Strukturen in einzelne Variablen.
    pub fn flatten(self, name: &str, sep: &str, out: &mut Vec<Var>) {
        let var = |info: String, rows: usize, problem: Option<String>, list| Var {
            part: Part { name: name.to_owned(), info, rows: rows as u64, problem },
            list,
        };
        match self {
            Node::Other(e) => out.push(var(String::new(), 0, Some(e), vec![])),
            Node::Text(t) => out.push(var(format!("{} × Text", t.len()), t.len(), t.is_empty().then(|| "Leer".into()), vec![Matrix::column(name.to_owned(), Cells::Text(t.clone()), t.len(), None)])),
            Node::Num(a) => {
                let total: usize = a.dims.iter().product();
                // Vektoren stehen immer als Spalte, mehr als zwei Dimensionen nebeneinander.
                let first = a.dims.first().copied().unwrap_or(1);
                let (rows, cols) = if total == 0 { (0, 0) } else if first == 1 && total == a.dims.iter().copied().max().unwrap_or(1) { (total, 1) } else { (first, total / first) };
                let info = format!("{} {}{}", size_of_dims(&a.dims), a.class, if a.im.is_some() { ", komplex" } else { "" });
                let make = |name: String, bytes: Vec<u8>| Matrix {
                    name,
                    cells: Cells::Num { num: a.num, big: a.big, bytes, show: Show::Number },
                    rows,
                    cols,
                    by_row: a.by_row && cols > 1,
                    valid: None,
                };
                let list = match a.im {
                    Some(im) => vec![make(format!("{name}_real"), a.re), make(format!("{name}_imag"), im)],
                    None => vec![make(name.to_owned(), a.re)],
                };
                out.push(var(info, rows, (total == 0).then(|| "Leer".into()), list));
            }
            Node::Cell(dims, list) => {
                if list.is_empty() {
                    out.push(var(format!("{} cell", size_of_dims(&dims)), 0, Some("Leer".into()), vec![]));
                } else if list.iter().all(Node::single) {
                    let t: Vec<String> = list.iter().map(Node::cell).collect();
                    out.push(var(format!("{} cell", size_of_dims(&dims)), t.len(), None, vec![Matrix::column(name.to_owned(), Cells::Text(t), list.len(), None)]));
                } else if list.len() > 1000 {
                    out.push(var(format!("{} cell", size_of_dims(&dims)), 0, Some("Zu viele verschieden große Elemente".into()), vec![]));
                } else {
                    for (i, n) in list.into_iter().enumerate() {
                        n.flatten(&format!("{name}{{{}}}", i + 1), sep, out);
                    }
                }
            }
            Node::Struct(dims, fields) => {
                for (f, mut values) in fields {
                    let path = if name.is_empty() { f } else { format!("{name}{sep}{f}") };
                    if values.len() == 1 {
                        values.remove(0).flatten(&path, sep, out);
                    } else {
                        Node::Cell(dims.clone(), values).flatten(&path, sep, out);
                    }
                }
            }
        }
    }
}

pub fn parts(vars: &[Var]) -> Vec<Part> {
    vars.iter().map(|v| v.part.clone()).collect()
}

/// Schreibt die gewählten Variablen nebeneinander in eine Tabelle.
pub fn write(vars: Vec<Var>, want: &[String], sink: &mut Sink, p: &Progress) -> Result<Shape, String> {
    let mut list: Vec<Matrix> = vec![];
    for v in vars.into_iter().filter(|v| want.contains(&v.part.name)) {
        if let Some(e) = v.part.problem {
            return Err(format!("„{}“: {e}", v.part.name));
        }
        list.extend(v.list);
    }
    let n = list.first().ok_or("Die gewählten Variablen gibt es in der Datei nicht.")?.rows;
    if list.iter().any(|m| m.rows != n) {
        return Err("Die Variablen sind verschieden lang und passen nicht in eine Tabelle.".into());
    }
    for m in &list {
        let have = match &m.cells {
            Cells::Num { num, bytes, .. } => bytes.len() / num.size(),
            Cells::Wide(v, _) => v.len(),
            Cells::Text(t) => t.len(),
        };
        if have < m.rows * m.cols {
            return Err(format!("„{}“ ist beschädigt: {have} statt {} Werte.", m.name, m.rows * m.cols));
        }
    }
    let names: Vec<String> = list.iter().flat_map(|m| numbered(&m.name, m.cols)).collect();
    p.done.store(0, Relaxed);
    p.total.store(n as u64, Relaxed);
    header(sink, &names)?;
    body(sink, &list, n, p)?;
    Ok(fixed(names.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(f: impl FnOnce(&mut Vec<u8>)) -> String {
        let mut o = vec![];
        f(&mut o);
        String::from_utf8(o).unwrap()
    }

    #[test]
    fn zahlen_als_text() {
        for (v, t) in [(0.1, "0,1"), (3.0, "3"), (-1.5e-7, "-1,5e-7"), (1e300, "1e300"), (f64::NAN, "NaN"), (f64::INFINITY, "inf")] {
            assert_eq!(s(|o| Val::F64(v).put(o)).replace('+', ""), t);
        }
        assert_eq!(s(|o| Val::F32(0.1).put(o)), "0,1");
        assert_eq!(s(|o| Val::Int(u64::MAX as i128).put(o)), "18446744073709551615");
        for (v, k, t) in [(12345, 2, "123,45"), (-5, 3, "-0,005"), (100, 2, "1"), (0, 4, "0"), (120, 3, "0,12"), (7, 0, "7")] {
            assert_eq!(s(|o| decimal(v, k, o)), t);
        }
        assert_eq!(s(|o| stamp(1_772_366_400_001_000, 1_000_000, o)), "2026-03-01 12:00:00.001");
        assert_eq!(s(|o| stamp(-1, 1000, o)), "1969-12-31 23:59:59.999");
        assert_eq!(s(|o| text("a;\"b\"\nc", o)), "\"a;\"\"b\"\" c\"");
    }

    #[test]
    fn zahlentypen() {
        assert_eq!(Num::I24.read(&[0xFE, 0xFF, 0xFF], false), Val::Int(-2));
        assert_eq!(Num::I24.read(&[0x80, 0, 0], true), Val::Int(-8_388_608));
        assert_eq!(Num::U24.read(&[0xFE, 0xFF, 0xFF], false), Val::Int(0xFF_FFFE));
        assert_eq!(Num::I16.read(&[0xFF, 0xFE], true), Val::Int(-2));
        assert_eq!(Num::F32.read(&1.5f32.to_be_bytes(), true), Val::F32(1.5));
    }
}
