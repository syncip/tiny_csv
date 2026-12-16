//! Binärdateien, deren Aufbau der Anwender beschreibt

use super::table::{Num, Val, decimal, header, numbered, rows, stamp, text};
use super::{DELIM, Sink, fixed};
use crate::core::detect::decode_cp1252;
use crate::core::doc::Shape;
use crate::core::job::Progress;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering::Relaxed;

/// Schreibweisen für Zeitpunkte
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Stamp {
    /// Sekunden seit 1970 als uint32
    Unix32,
    /// Sekunden seit 1970 als Gleitkommazahl
    UnixF64,
    UnixMs,
    UnixUs,
    UnixNs,
    /// 100 ns seit 1601
    FileTime,
    /// 128 Bit: Sekunden seit 1904 und Bruchteil
    LabView,
    /// Tage seit dem 30.12.1899 als Gleitkommazahl, wie in Excel
    Ole,
}

impl Stamp {
    pub const ALL: [(Stamp, &str); 8] = [
        (Stamp::Unix32, "Unix-Zeit in s (uint32)"),
        (Stamp::UnixF64, "Unix-Zeit in s (float64)"),
        (Stamp::UnixMs, "Unix-Zeit in ms (int64)"),
        (Stamp::UnixUs, "Unix-Zeit in µs (int64)"),
        (Stamp::UnixNs, "Unix-Zeit in ns (int64)"),
        (Stamp::FileTime, "Windows FILETIME (uint64)"),
        (Stamp::LabView, "LabVIEW-Zeitstempel (128 Bit)"),
        (Stamp::Ole, "Excel-Datum (float64)"),
    ];

    fn size(self) -> usize {
        match self {
            Stamp::Unix32 => 4,
            Stamp::LabView => 16,
            _ => 8,
        }
    }

    fn put(self, b: &[u8], big: bool, out: &mut Vec<u8>) {
        let int = |n: Num, at: usize| if let Val::Int(i) = n.read(&b[at..], big) { i } else { 0 };
        // Werte jenseits des Jahres 9999 sind keine Zeit, sondern ein falscher Aufbau.
        let mut show = |ticks: i128, per: i64| {
            if (-62_135_596_800..253_402_300_800).contains(&ticks.div_euclid(per as i128))
                && let Ok(t) = i64::try_from(ticks)
            {
                stamp(t, per, out);
            }
        };
        let float = |factor: f64, shift: f64| {
            let v = (Num::F64.read(b, big).f64() * factor + shift) * 1e6;
            if v.is_finite() { v.round() as i128 } else { i128::MAX }
        };
        match self {
            Stamp::Unix32 => show(int(Num::U32, 0), 1),
            Stamp::UnixF64 => show(float(1.0, 0.0), 1_000_000),
            Stamp::UnixMs => show(int(Num::I64, 0), 1_000),
            Stamp::UnixUs => show(int(Num::I64, 0), 1_000_000),
            Stamp::UnixNs => show(int(Num::I64, 0), 1_000_000_000),
            Stamp::FileTime => show(int(Num::U64, 0) - 116_444_736_000_000_000, 10_000_000),
            Stamp::LabView => {
                let (s, f) = if big { (int(Num::I64, 0), int(Num::U64, 8)) } else { (int(Num::I64, 8), int(Num::U64, 0)) };
                show((s - 2_082_844_800) * 1_000_000 + ((f * 1_000_000) >> 64), 1_000_000);
            }
            Stamp::Ole => show(float(86_400.0, -25_569.0 * 86_400.0), 1_000_000),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Ty {
    Num(Num),
    Time(Stamp),
    /// Text fester Länge
    Text(u32),
    /// Bytes, die niemand braucht
    Skip(u32),
}

impl Ty {
    pub fn size(self) -> usize {
        match self {
            Ty::Num(n) => n.size(),
            Ty::Time(s) => s.size(),
            Ty::Text(n) | Ty::Skip(n) => n as usize,
        }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Field {
    pub name: String,
    pub unit: String,
    pub ty: Ty,
    /// So viele Werte hintereinander, jeder eine eigene Spalte
    pub count: u32,
    /// Messwert = Rohwert · `factor` + `offset`
    pub factor: f64,
    pub offset: f64,
}

impl Default for Field {
    fn default() -> Self {
        Self { name: String::new(), unit: String::new(), ty: Ty::Num(Num::F64), count: 1, factor: 1.0, offset: 0.0 }
    }
}

impl Field {
    pub fn size(&self) -> usize {
        self.ty.size() * self.count as usize
    }

    fn shown(&self) -> usize {
        if matches!(self.ty, Ty::Skip(_)) { 0 } else { self.count as usize }
    }

    fn label(&self, i: usize) -> String {
        if self.name.trim().is_empty() { format!("Feld {}", i + 1) } else { self.name.trim().to_owned() }
    }

    fn put(&self, b: &[u8], big: bool, scale: Option<(i128, i128, u32)>, out: &mut Vec<u8>) {
        match self.ty {
            Ty::Num(n) => {
                let v = n.read(b, big);
                if self.factor == 1.0 && self.offset == 0.0 {
                    return v.put(out);
                }
                // Ganze Zahlen dezimal gerechnet: 3 · 0,1 ergibt 0,3 und nicht 0,30000000000000004.
                if let (Val::Int(i), Some((m, o, k))) = (v, scale)
                    && let Some(r) = i.checked_mul(m).and_then(|r| r.checked_add(o))
                {
                    return decimal(r, k, out);
                }
                let r = v.f64() * self.factor + self.offset;
                if n == Num::F32 { Val::F32(r as f32).put(out) } else { Val::F64(r).put(out) }
            }
            Ty::Time(s) => s.put(b, big, out),
            Ty::Text(_) => {
                let b = b.split(|c| *c == 0).next().unwrap_or(b);
                let s = std::str::from_utf8(b).map_or_else(|_| decode_cp1252(b), str::to_owned);
                text(s.trim_end(), out);
            }
            Ty::Skip(_) => {}
        }
    }
}

/// Zerlegt eine Zahl in Ziffern und Stellen: 0,025 wird (25, 3).
fn digits(v: f64) -> Option<(i128, u32)> {
    let s = format!("{v:e}");
    let (m, e) = s.split_once('e')?;
    let (whole, frac) = m.split_once('.').unwrap_or((m, ""));
    let (n, k): (i128, i32) = (format!("{whole}{frac}").parse().ok()?, frac.len() as i32 - e.parse::<i32>().ok()?);
    if k.abs() > 18 {
        return None;
    }
    Some(if k < 0 { (n * 10i128.pow(-k as u32), 0) } else { (n, k as u32) })
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    /// Bytes vor den Daten
    pub skip: u64,
    /// Bytes nach den Daten
    pub tail: u64,
    /// Höchstes Byte zuerst (Big Endian)
    pub big: bool,
    /// Erst alle Werte des ersten Felds, dann alle des zweiten
    pub blocks: bool,
    pub fields: Vec<Field>,
    /// Messwerte je Sekunde für eine Zeitspalte; 0: keine
    pub rate: f64,
}

impl Default for Layout {
    fn default() -> Self {
        Self { skip: 0, tail: 0, big: false, blocks: false, fields: vec![Field { name: "Wert".into(), ..Default::default() }], rate: 0.0 }
    }
}

/// Wie gut der Aufbau zur Dateigröße passt
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Fit {
    pub rows: u64,
    /// Bytes, die am Ende keine ganze Zeile mehr ergeben
    pub rest: u64,
}

impl Layout {
    pub fn record(&self) -> u64 {
        self.fields.iter().map(|f| f.size() as u64).sum()
    }

    pub fn fit(&self, len: u64) -> Fit {
        let body = len.saturating_sub(self.skip).saturating_sub(self.tail);
        let size = self.record();
        match body.checked_div(size) {
            Some(rows) => Fit { rows, rest: body % size },
            None => Fit { rows: 0, rest: body },
        }
    }

    pub fn check(&self, len: u64) -> Result<(), String> {
        if self.fields.iter().all(|f| f.shown() == 0) {
            return Err("Lege mindestens ein Feld an.".into());
        }
        if self.fields.iter().any(|f| f.size() == 0) {
            return Err("Jedes Feld braucht mindestens ein Byte.".into());
        }
        if self.fields.iter().any(|f| !f.factor.is_finite() || !f.offset.is_finite()) || !self.rate.is_finite() {
            return Err("Faktor, Versatz und Abtastrate müssen Zahlen sein.".into());
        }
        if self.fit(len).rows == 0 {
            return Err(format!("Die Datei hat {len} Byte. Das reicht nicht für Vorspann und eine ganze Zeile."));
        }
        Ok(())
    }

    pub fn names(&self) -> Vec<String> {
        let mut out = vec![];
        if self.rate > 0.0 {
            out.push("Zeit [s]".to_owned());
        }
        for (i, f) in self.fields.iter().enumerate().filter(|f| f.1.shown() > 0) {
            let unit = if f.unit.trim().is_empty() { String::new() } else { format!(" [{}]", f.unit.trim()) };
            out.extend(numbered(&f.label(i), f.shown()).map(|n| n + &unit));
        }
        out
    }

    /// Feld, zu dem das Byte `at` gehört
    pub fn field_at(&self, at: u64, len: u64) -> Option<usize> {
        let fit = self.fit(len);
        let (at, size) = (at.checked_sub(self.skip)?, self.record());
        if at >= fit.rows * size {
            return None;
        }
        let (mut at, each) = if self.blocks { (at, fit.rows) } else { (at % size, 1) };
        for (i, f) in self.fields.iter().enumerate() {
            let n = f.size() as u64 * each;
            if at < n {
                return Some(i);
            }
            at -= n;
        }
        None
    }

    /// Schreibt Zeilen ohne Prüfung; `data` ist die ganze Datei.
    fn row<'a>(&'a self, data: &'a [u8]) -> impl Fn(usize, &mut Vec<u8>) + Sync + 'a {
        let n = self.fit(data.len() as u64).rows as usize;
        let size = self.record() as usize;
        // Anfang jedes Felds, Schritt von Zeile zu Zeile, Schritt von Wert zu Wert und Skalierung
        type Plan<'a> = (&'a Field, usize, usize, usize, Option<(i128, i128, u32)>);
        let mut at = self.skip as usize;
        let plan: Vec<Plan<'a>> = self
            .fields
            .iter()
            .map(|f| {
                let one = f.ty.size();
                let start = at;
                at += if self.blocks { f.size() * n } else { f.size() };
                let scale = digits(f.factor).zip(digits(f.offset)).and_then(|((m, a), (o, b))| {
                    let k = a.max(b);
                    Some((m.checked_mul(10i128.pow(k - a))?, o.checked_mul(10i128.pow(k - b))?, k))
                });
                if self.blocks { (f, start, one, one * n, scale) } else { (f, start, size, one, scale) }
            })
            .collect();
        move |r, out| {
            let mut first = true;
            let mut next = |out: &mut Vec<u8>| {
                if !std::mem::take(&mut first) {
                    out.push(DELIM);
                }
            };
            if self.rate > 0.0 {
                next(out);
                Val::F64(r as f64 / self.rate).put(out);
            }
            for (f, start, down, right, scale) in &plan {
                for k in 0..f.shown() {
                    next(out);
                    f.put(&data[start + r * down + k * right..][..f.ty.size()], self.big, *scale, out);
                }
            }
        }
    }

    /// Erste Zeilen für die Vorschau
    pub fn preview(&self, data: &[u8], n: usize) -> Vec<String> {
        if self.check(data.len() as u64).is_err() {
            return vec![];
        }
        let f = self.row(data);
        (0..n.min(self.fit(data.len() as u64).rows as usize))
            .map(|r| {
                let mut out = vec![];
                f(r, &mut out);
                String::from_utf8(out).unwrap_or_default()
            })
            .collect()
    }

    pub fn write(&self, data: &[u8], sink: &mut Sink, p: &Progress) -> Result<Shape, String> {
        self.check(data.len() as u64)?;
        let (n, names) = (self.fit(data.len() as u64).rows as usize, self.names());
        p.total.store(n as u64, Relaxed);
        header(sink, &names)?;
        rows(sink, n, names.len(), p, self.row(data))?;
        Ok(fixed(names.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(name: &str, ty: Ty) -> Field {
        Field { name: name.into(), ty, ..Default::default() }
    }

    #[test]
    fn datensaetze_mit_vorspann() {
        let mut b = b"KOPF".to_vec();
        for i in 0..3i16 {
            b.extend((1_772_366_400_000i64 + i as i64 * 250).to_le_bytes());
            b.extend((i * 3 - 1).to_le_bytes());
            b.extend([9, 9]);
            for k in 0..2 {
                b.extend((i as f32 + k as f32 * 0.1).to_le_bytes());
            }
            b.extend(b"a;\xB0\0");
        }
        b.push(7);
        let l = Layout {
            skip: 4,
            fields: vec![
                field("Zeit", Ty::Time(Stamp::UnixMs)),
                Field { unit: "kN".into(), factor: 0.1, offset: 0.05, ..field("Kraft", Ty::Num(Num::I16)) },
                field("", Ty::Skip(2)),
                Field { count: 2, ..field("Kanal", Ty::Num(Num::F32)) },
                field("", Ty::Text(4)),
            ],
            ..Default::default()
        };
        assert_eq!(l.fit(b.len() as u64), Fit { rows: 3, rest: 1 });
        assert_eq!(l.names(), ["Zeit", "Kraft [kN]", "Kanal_1", "Kanal_2", "Feld 5"]);
        assert_eq!(
            l.preview(&b, 9),
            ["2026-03-01 12:00:00;-0,05;0;0,1;\"a;°\"", "2026-03-01 12:00:00.250;0,25;1;1,1;\"a;°\"", "2026-03-01 12:00:00.500;0,55;2;2,1;\"a;°\""]
        );
        assert_eq!([0, 4, 12, 14, 16, 24, 28].map(|i| l.field_at(i, b.len() as u64)), [None, Some(0), Some(1), Some(2), Some(3), Some(4), Some(0)]);
        assert_eq!(l.field_at(b.len() as u64 - 1, b.len() as u64), None);
    }

    #[test]
    fn bloecke_und_big_endian() {
        let mut b = vec![];
        (0..4u16).for_each(|i| b.extend(i.to_be_bytes()));
        (0..8u8).for_each(|i| b.push(i * 10));
        let l = Layout {
            big: true,
            blocks: true,
            rate: 10.0,
            fields: vec![field("a", Ty::Num(Num::U16)), Field { count: 2, ..field("b", Ty::Num(Num::U8)) }],
            ..Default::default()
        };
        assert_eq!(l.preview(&b, 9), ["0;0;0;40", "0,1;1;10;50", "0,2;2;20;60", "0,3;3;30;70"]);
        assert_eq!([7, 8, 15].map(|i| l.field_at(i, 16)), [Some(0), Some(1), Some(1)]);
    }

    #[test]
    fn zeitpunkte() {
        let s = |t: Stamp, b: &[u8], big| {
            let mut o = vec![];
            t.put(b, big, &mut o);
            String::from_utf8(o).unwrap()
        };
        let want = "2026-03-01 12:00:00.500";
        let unix = 1_772_366_400i64;
        assert_eq!(s(Stamp::Unix32, &(unix as u32).to_le_bytes(), false), "2026-03-01 12:00:00");
        assert_eq!(s(Stamp::UnixF64, &(unix as f64 + 0.5).to_be_bytes(), true), want);
        assert_eq!(s(Stamp::UnixNs, &(unix * 1_000_000_000 + 500_000_000).to_le_bytes(), false), want);
        assert_eq!(s(Stamp::FileTime, &((unix + 11_644_473_600) * 10_000_000 + 5_000_000).to_le_bytes(), false), want);
        assert_eq!(s(Stamp::Ole, &(unix as f64 / 86_400.0 + 25_569.0 + 0.5 / 86_400.0).to_le_bytes(), false), want);
        let mut lv = (unix + 2_082_844_800).to_be_bytes().to_vec();
        lv.extend((1u64 << 63).to_be_bytes());
        assert_eq!(s(Stamp::LabView, &lv, true), want);
        lv.reverse();
        assert_eq!(s(Stamp::LabView, &lv, false), want);
        // Unsinnige Werte bleiben leer statt das Programm zu stören.
        assert_eq!(s(Stamp::UnixNs, &[0x7F; 8], false).len(), want.len() + 6);
        assert_eq!(s(Stamp::UnixMs, &[0x7F; 8], false), "");
        assert_eq!(s(Stamp::Ole, &f64::NAN.to_le_bytes(), false), "");
    }

    #[test]
    fn unbrauchbarer_aufbau() {
        let l = Layout { skip: 100, ..Default::default() };
        assert!(l.check(50).is_err() && l.preview(&[0; 50], 5).is_empty());
        assert!(Layout { fields: vec![], ..Default::default() }.check(50).is_err());
        assert!(Layout { fields: vec![field("x", Ty::Skip(4))], ..Default::default() }.check(50).is_err());
        assert!(Layout { fields: vec![field("x", Ty::Text(0))], ..Default::default() }.check(50).is_err());
        assert_eq!([digits(0.025), digits(250.0), digits(-1.5), digits(1e-30)], [Some((25, 3)), Some((250, 0)), Some((-15, 1)), None]);
    }
}
