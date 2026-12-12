//! Erkennt Kodierung, Trennzeichen, Dezimaltrenner, Kopfzeile und Datenbeginn.

use super::parse::{for_fields, parse_num, parse_time, trim_field};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Enc {
    Utf8,
    Cp1252,
}

/// Wie die Datei zu lesen ist. Zeilennummern sind nullbasiert und logisch.
#[derive(Clone, PartialEq, Debug)]
pub struct Format {
    pub enc: Enc,
    pub bom: bool,
    pub delim: u8,
    pub decimal: u8,
    /// Zeilenumbrüche innerhalb von Anführungszeichen erlauben.
    pub quoted_newlines: bool,
    pub crlf: bool,
    pub header_row: Option<u64>,
    pub unit_row: Option<u64>,
    pub data_start: u64,
}

impl Format {
    /// Erste Zeile des Tabellenbereichs; davor liegen Metadaten.
    pub fn table_top(&self) -> u64 {
        self.header_row.unwrap_or(self.data_start).min(self.data_start)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Number,
    /// Datum mit Uhrzeit, Sekunden seit 1970
    Time,
    /// Nur Datum, Sekunden seit 1970
    Date,
    /// Nur Uhrzeit, Sekunden seit Mitternacht
    Clock,
    Text,
}

impl Kind {
    pub const ALL: [(Kind, &str); 5] = [
        (Kind::Number, "Zahl"),
        (Kind::Time, "Datum mit Uhrzeit"),
        (Kind::Date, "Datum"),
        (Kind::Clock, "Uhrzeit"),
        (Kind::Text, "Text"),
    ];

    pub fn is_time(self) -> bool {
        matches!(self, Kind::Time | Kind::Date | Kind::Clock)
    }
}

pub const DELIMS: [u8; 5] = [b';', b'\t', b',', b'|', b' '];

fn lines(bytes: &[u8], max: usize) -> Vec<&[u8]> {
    bytes
        .split(|&b| b == b'\n')
        .take(max)
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .collect()
}

fn fields(line: &[u8], delim: u8) -> Vec<&[u8]> {
    super::parse::split_offsets(line, delim)
        .windows(2)
        .map(|w| &line[w[0] as usize..(w[1] - 1) as usize])
        .collect()
}

fn is_value(f: &[u8], delim: u8) -> bool {
    parse_num(f, b'.').is_some() || (delim != b',' && parse_num(f, b',').is_some()) || parse_time(f).is_some()
}

fn mode(it: impl Iterator<Item = usize>) -> (usize, usize) {
    let mut counts = std::collections::BTreeMap::new();
    for n in it {
        *counts.entry(n).or_insert(0usize) += 1;
    }
    counts.into_iter().max_by_key(|&(n, c)| (c, n)).unwrap_or((1, 0))
}

pub struct Detected {
    pub format: Format,
    pub columns: usize,
}

/// `head` beginnt am Dateianfang (ohne BOM), `middle` ist ein Ausschnitt aus der Mitte.
pub fn detect(head: &[u8], middle: &[u8], complete: bool) -> Detected {
    let mut top = lines(head, 2000);
    if !complete && top.len() > 1 && top.len() < 2000 {
        top.pop(); // letzte Zeile ist womöglich abgeschnitten
    }
    while top.len() > 1 && top.last().is_some_and(|l| l.is_empty()) {
        top.pop();
    }
    let mut body: Vec<&[u8]> = Vec::new();
    if !middle.is_empty() {
        let l = lines(middle, 60);
        if l.len() > 3 {
            body = l[1..l.len() - 1].to_vec();
        }
    }
    if body.is_empty() {
        body = top[top.len() / 2..].iter().copied().take(60).collect();
    }
    body.retain(|l| !l.is_empty());

    let mut best = (f64::MIN, DELIMS[0]);
    for d in DELIMS {
        let (n, hits) = mode(body.iter().map(|l| fields(l, d).len()));
        if n < 2 {
            continue;
        }
        let consistency = hits as f64 / body.len().max(1) as f64;
        let (mut vals, mut total) = (0, 0);
        for l in body.iter().take(20) {
            for f in fields(l, d).iter().take(200) {
                if !trim_field(f).is_empty() {
                    total += 1;
                    vals += is_value(f, d) as usize;
                }
            }
        }
        let numeric = vals as f64 / total.max(1) as f64;
        let bias = if d == b' ' { 0.5 } else { 1.0 };
        let score = consistency * (0.1 + numeric) * bias;
        if score > best.0 + 1e-9 {
            best = (score, d);
        }
    }
    let delim = best.1;

    let (mut comma, mut dot) = (0, 0);
    for l in body.iter().chain(top.iter().rev().take(50)) {
        for f in fields(l, delim).iter().take(500) {
            let f = trim_field(f);
            if f.contains(&b',') && delim != b',' && parse_num(f, b',').is_some() {
                comma += 1;
            }
            if f.contains(&b'.') && parse_num(f, b'.').is_some() {
                dot += 1;
            }
        }
    }
    let decimal = if comma > dot { b',' } else { b'.' };

    let (cols, _) = mode(body.iter().map(|l| fields(l, delim).len()));
    let is_val = |f: &[u8]| parse_num(f, decimal).is_some() || parse_time(f).is_some();
    let mut numeric = vec![0usize; cols];
    for l in &body {
        for (i, f) in fields(l, delim).iter().enumerate().take(cols) {
            numeric[i] += is_val(f) as usize;
        }
    }
    let numeric: Vec<bool> = numeric.iter().map(|&c| c * 2 > body.len()).collect();
    let n_numeric = numeric.iter().filter(|&&b| b).count();

    let fits = |l: &[u8]| {
        let f = fields(l, delim);
        if f.len().abs_diff(cols) > 1 {
            return false;
        }
        if n_numeric == 0 {
            return f.len() == cols;
        }
        let ok = f
            .iter()
            .zip(&numeric)
            .filter(|(f, n)| **n && (is_val(f) || trim_field(f).is_empty()))
            .count();
        let filled = f.iter().zip(&numeric).filter(|(f, n)| **n && is_val(f)).count();
        ok * 10 >= n_numeric * 8 && filled > 0
    };
    let first = (0..top.len())
        .find(|&i| top[i..].iter().take(4).filter(|l| !l.is_empty()).all(|l| fits(l)) && fits(top[i]))
        .unwrap_or(0);

    let (mut header_row, mut unit_row, mut data_start) = (None, None, first);
    let width = |i: usize| fields(top[i], delim).len();
    let filled = |i: usize| fields(top[i], delim).iter().filter(|f| !trim_field(f).is_empty()).count();
    let near = |i: usize| width(i).abs_diff(cols) <= 1 && filled(i) * 2 >= cols;
    if n_numeric == 0 {
        if cols > 1 && top.len() > first + 1 {
            header_row = Some(first as u64);
            data_start = first + 1;
        }
    } else {
        let mut i = first;
        while i > 0 && top[i - 1].is_empty() {
            i -= 1;
        }
        if i > 0 && width(i - 1).abs_diff(cols) <= 1 {
            let last = i - 1;
            let units = fields(top[last], delim).iter().all(|f| looks_like_unit(trim_field(f)));
            if last > 0 && units && near(last - 1) {
                header_row = Some(last as u64 - 1);
                unit_row = Some(last as u64);
            } else if near(last) || (cols <= 2 && filled(last) > 0) {
                header_row = Some(last as u64);
            }
        }
    }

    let quotes = memchr::memchr(b'"', head).is_some() || memchr::memchr(b'"', middle).is_some();
    let columns = top.iter().chain(body.iter()).map(|l| {
        let mut n = 0;
        for_fields(l, delim, |_, _| {
            n += 1;
            true
        });
        n
    });
    Detected {
        columns: columns.max().unwrap_or(1),
        format: Format {
            enc: Enc::Utf8,
            bom: false,
            delim,
            decimal,
            quoted_newlines: quotes,
            crlf: memchr::memchr(b'\n', head).is_some_and(|p| p > 0 && head[p - 1] == b'\r'),
            header_row,
            unit_row,
            data_start: data_start as u64,
        },
    }
}

fn looks_like_unit(f: &[u8]) -> bool {
    if f.is_empty() || f == b"-" {
        return true;
    }
    if matches!((f[0], f[f.len() - 1]), (b'[', b']') | (b'(', b')')) {
        return true;
    }
    const UNITS: &[&str] = &[
        "s", "ms", "us", "µs", "ns", "min", "h", "hz", "khz", "mhz", "m", "mm", "cm", "µm", "um", "nm", "km", "v", "mv",
        "µv", "kv", "a", "ma", "µa", "w", "kw", "mw", "n", "kn", "nm", "g", "kg", "t", "°c", "c", "k", "%", "bar",
        "mbar", "pa", "kpa", "mpa", "hpa", "1/min", "rpm", "°", "deg", "rad", "m/s", "mm/s", "m/s²", "m/s2", "l/min",
        "ohm", "ω", "kohm", "db", "counts", "j", "nm", "n/mm²", "µm/m", "lx", "ph",
    ];
    let s = String::from_utf8(f.to_vec()).unwrap_or_else(|_| decode_cp1252(f)).to_lowercase();
    UNITS.contains(&s.as_str())
}

const CP1252_HIGH: [u16; 32] = [
    0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x8D, 0x017D,
    0x8F, 0x90, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x9D,
    0x017E, 0x0178,
];

pub fn decode_cp1252(b: &[u8]) -> String {
    b.iter()
        .map(|&b| match b {
            0x80..=0x9F => char::from_u32(CP1252_HIGH[(b - 0x80) as usize] as u32).unwrap_or('?'),
            _ => b as char,
        })
        .collect()
}

pub fn encode(s: &str, enc: Enc, out: &mut Vec<u8>) {
    match enc {
        Enc::Utf8 => out.extend_from_slice(s.as_bytes()),
        Enc::Cp1252 => out.extend(s.chars().map(|c| match c as u32 {
            0..=0x7F | 0xA0..=0xFF => c as u8,
            u => CP1252_HIGH.iter().position(|&h| h as u32 == u).map_or(b'?', |p| 0x80 + p as u8),
        })),
    }
}

/// Kodierung anhand einer Stichprobe; ein abgeschnittenes Zeichen am Ende ist erlaubt.
pub fn detect_encoding(sample: &[u8]) -> Enc {
    match std::str::from_utf8(sample) {
        Err(e) if e.error_len().is_some() => Enc::Cp1252,
        _ => Enc::Utf8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Detected {
        detect(s.as_bytes(), b"", true)
    }

    #[test]
    fn deutsch_mit_metadaten() {
        let mut s = String::from("Gerät: XY\r\nPrüfer;Max\r\n\r\nZeit;Kraft;Weg\r\ns;kN;mm\r\n");
        for i in 0..40 {
            s += &format!("{},5;{},25;-0,{}\r\n", i, i * 2, i);
        }
        let r = d(&s);
        assert_eq!((r.format.delim, r.format.decimal), (b';', b','));
        assert_eq!(r.format.header_row, Some(3));
        assert_eq!(r.format.unit_row, Some(4));
        assert_eq!(r.format.data_start, 5);
        assert_eq!(r.columns, 3);
        assert!(r.format.crlf);
    }

    #[test]
    fn englisch_und_tab() {
        let r = d("time,a,b\n2026-01-01 10:00:00,1.5,2\n2026-01-01 10:00:01,1.6,3\n2026-01-01 10:00:02,1.7,4\n");
        assert_eq!((r.format.delim, r.format.decimal), (b',', b'.'));
        assert_eq!((r.format.header_row, r.format.data_start), (Some(0), 1));
        let r = d("1,5\t2,5\t3\n1,6\t2,6\t4\n1,7\t2,7\t5\n");
        assert_eq!((r.format.delim, r.format.decimal), (b'\t', b','));
        assert_eq!((r.format.header_row, r.format.data_start), (None, 0));
    }

    #[test]
    fn scanner_ohne_kopf() {
        let row = (0..300).map(|i| format!("{}.{:03}", i % 7, i)).collect::<Vec<_>>().join(",");
        let r = d(&vec![row; 20].join("\n"));
        assert_eq!((r.format.delim, r.columns), (b',', 300));
        assert_eq!((r.format.header_row, r.format.data_start), (None, 0));
    }

    #[test]
    fn reiner_text() {
        let r = d("Name;Ort\nA;B\nC;D\n");
        assert_eq!((r.format.delim, r.format.header_row, r.format.data_start), (b';', Some(0), 1));
    }

    #[test]
    fn cp1252() {
        assert_eq!(detect_encoding(b"Temperatur \xB0C"), Enc::Cp1252);
        assert_eq!(detect_encoding("µm".as_bytes()), Enc::Utf8);
        let mut out = vec![];
        encode("µm € °", Enc::Cp1252, &mut out);
        assert_eq!(decode_cp1252(&out), "µm € °");
    }
}
