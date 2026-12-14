//! Erkennt Kodierung, Trennzeichen, Dezimaltrenner, Kopfzeile und Datenbeginn.

use super::parse::{for_fields, parse_num, parse_time, time_kind, trim_field};

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Enc {
    Utf8,
    Cp1252,
}

/// Wie die Datei zu lesen ist. Zeilennummern sind nullbasiert und logisch.
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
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

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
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

/// Gestalt eines Feldes. Auch unbekannte Zeitformate wie `17_Aug_26` haben eine feste Gestalt.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Class {
    Number,
    Time(Kind),
    Shape(Vec<u8>),
    Text,
}

fn class(f: &[u8], decimal: u8) -> Option<Class> {
    let f = trim_field(f);
    if f.is_empty() {
        return None;
    }
    if parse_num(f, decimal).is_some() {
        return Some(Class::Number);
    }
    if let Some(k) = time_kind(f) {
        return Some(Class::Time(k));
    }
    if f.len() > 40 || f.iter().filter(|b| b.is_ascii_digit()).count() * 2 < f.len() {
        return Some(Class::Text);
    }
    let mut s: Vec<u8> = f
        .iter()
        .map(|b| match b {
            b'0'..=b'9' => b'9',
            b if b.is_ascii_alphabetic() || *b >= 128 => b'a',
            b => *b,
        })
        .collect();
    s.dedup();
    Some(Class::Shape(s))
}

/// Sucht Datenbeginn, Kopf- und Einheitenzeile. Zwischen Kopf und Daten darf ein Parameterblock liegen.
/// `None`, wenn keine Spalte Messwerte enthält.
fn find_rows(top: &[&[u8]], body: &[&[u8]], delim: u8, decimal: u8, cols: usize) -> Option<(Option<usize>, Option<usize>, usize)> {
    // Was steht weiter unten in der Datei üblicherweise in jeder Spalte?
    let mut tally: Vec<std::collections::HashMap<Class, usize>> = vec![Default::default(); cols];
    for l in body {
        for (t, f) in tally.iter_mut().zip(fields(l, delim)) {
            if let Some(c) = class(f, decimal) {
                *t.entry(c).or_insert(0) += 1;
            }
        }
    }
    let want: Vec<Option<(Class, bool)>> = tally
        .into_iter()
        .map(|t| {
            let total: usize = t.values().sum();
            let (c, n) = t.into_iter().max_by_key(|t| t.1)?;
            let always = total * 10 >= body.len() * 9;
            (c != Class::Text && n * 10 >= total * 8 && total * 2 >= body.len()).then_some((c, always))
        })
        .collect();
    let timed = want.iter().flatten().any(|w| w.0 != Class::Number);
    let full = want.iter().flatten().filter(|w| w.1).count();
    if want.iter().all(Option::is_none) {
        return None;
    }

    let is_data = |l: &[u8]| {
        let f = fields(l, delim);
        if f.len().abs_diff(cols) > 1 {
            return false;
        }
        let (mut hit, mut present, mut wrong) = (0, 0, 0);
        for (f, w) in f.iter().zip(&want) {
            let Some((w, always)) = w else { continue };
            match class(f, decimal) {
                None if *always && *w != Class::Number => return false,
                None => {}
                Some(c) if c == *w => {
                    hit += 1;
                    present += *always as usize;
                }
                // Zeitspalten müssen stimmen, an ihnen erkennt man Parameterzeilen.
                Some(_) if *w != Class::Number => return false,
                Some(_) => wrong += 1,
            }
        }
        hit > 0 && present * 2 >= full && if timed { wrong <= hit } else { wrong == 0 }
    };
    let ok: Vec<bool> = top.iter().map(|l| is_data(l)).collect();
    let steady = |i: usize| {
        let next: Vec<bool> = (i..top.len()).filter(|&k| !top[k].is_empty()).map(|k| ok[k]).take(20).collect();
        next.iter().filter(|b| **b).count() * 5 >= next.len() * 4
    };
    let first = (0..top.len()).find(|&i| ok[i] && steady(i)).or_else(|| ok.iter().position(|b| *b)).unwrap_or(0);

    // Beschriftungen: Text, wo unten Werte stehen, und mindestens halb so breit gefüllt wie die Tabelle
    let label = |i: usize| -> Option<(usize, bool)> {
        let f = fields(top[i], delim);
        let filled = f.iter().filter(|f| !trim_field(f).is_empty()).count();
        if f.len().abs_diff(cols) > 1 || (filled * 2 < cols && cols > 2) || filled == 0 {
            return None;
        }
        let over: Vec<_> = f.iter().zip(&want).filter(|(_, w)| w.is_some()).filter_map(|(f, _)| class(f, decimal)).collect();
        let values = over.iter().filter(|c| matches!(c, Class::Number | Class::Time(_))).count();
        (!over.is_empty() && values * 10 <= over.len()).then(|| (filled, f.iter().all(|f| looks_like_unit(trim_field(f)))))
    };
    let labels: Vec<(usize, usize, bool)> = (0..first).filter_map(|i| label(i).map(|(n, u)| (i, n, u))).collect();
    // Die am vollständigsten gefüllte Zeile ist der Kopf, bei Gleichstand die den Daten nächste.
    let best = |units: bool| labels.iter().filter(|l| l.2 == units).max_by_key(|l| (l.1, l.0)).map(|l| l.0);
    let (header, unit) = match (best(false), best(true)) {
        (Some(h), u) => (Some(h), u.filter(|u| *u > h)),
        (None, u) => (u, None),
    };
    // TwinCAT Scope schreibt je Kanal ein Spaltenpaar, und jede Kopfzeile nennt links, was rechts steht.
    let pairs = |i: usize, word: &str| {
        let f = fields(top[i], delim);
        cols >= 2 && f.len() >= cols - 1 && f.iter().step_by(2).all(|f| trim_field(f) == word.as_bytes())
    };
    let find = |word: &str| (0..first).find(|&i| pairs(i, word));
    if let (Some(h), Some(_)) = (find("Name"), find("SampleTime[ms]")) {
        return Some((Some(h), find("Unit").filter(|u| *u > h), first));
    }
    Some((header, unit, first))
}

pub struct Detected {
    pub format: Format,
    pub columns: usize,
}

/// `head` beginnt am Dateianfang (ohne BOM), `middle` ist ein Ausschnitt aus der Mitte.
pub fn detect(head: &[u8], middle: &[u8], complete: bool) -> Detected {
    detect_as(head, middle, complete, None)
}

/// Wie `detect`, mit bekanntem Trennzeichen und Dezimaltrenner
pub fn detect_as(head: &[u8], middle: &[u8], complete: bool, known: Option<(u8, u8)>) -> Detected {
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
        // Bei kurzen Dateien eher das Ende: vorn kann ein langer Parameterblock stehen.
        let tail = (top.len() / 4).max((top.len() / 2).min(5)).max(1);
        let from = if top.len() >= 200 { top.len() / 2 } else { top.len().saturating_sub(tail) };
        body = top[from..].iter().copied().take(60).collect();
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
    let delim = known.map_or(best.1, |k| k.0);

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
    let decimal = known.map_or(if comma > dot { b',' } else { b'.' }, |k| k.1);

    let (cols, _) = mode(body.iter().map(|l| fields(l, delim).len()));
    let (header_row, unit_row, data_start) = find_rows(&top, &body, delim, decimal, cols).unwrap_or_else(|| {
        // Reiner Text: erste Zeile in voller Breite ist der Kopf.
        let first = top.iter().position(|l| fields(l, delim).len() == cols).unwrap_or(0);
        if cols > 1 && top.len() > first + 1 { (Some(first), None, first + 1) } else { (None, None, first) }
    });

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
            header_row: header_row.map(|r| r as u64),
            unit_row: unit_row.map(|r| r as u64),
            data_start: data_start as u64,
        },
    }
}

/// Trennt eine Einheit ab, die in Klammern am Ende des Namens steht: „Weg (mm)“.
pub fn split_unit(name: &str) -> (String, String) {
    let cut = name.trim_end().strip_suffix([')', ']']).and_then(|n| n.rsplit_once(['(', '[']));
    match cut {
        // Nur bekannte Einheiten: „Kraft (gefiltert)“ bleibt ganz.
        Some((n, u)) if !u.trim().is_empty() && !n.trim().is_empty() && looks_like_unit(u.trim().as_bytes()) => (n.trim().into(), u.trim().into()),
        _ => (name.to_owned(), String::new()),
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

    /// Kopf in Zeile 1, danach ein Parameterblock in voller Breite, Daten ab Zeile 22.
    fn pruefstand(rows: usize, vorspann: usize) -> String {
        let mut s = "Version;1;;;\n".repeat(vorspann);
        s += "CSV.Datum;CSV.Zeitstempel;CSV.Position;CSV.Geschwindigkeit;CSV.Kraft\n";
        s += "Parameter START;**********;0.000;0.000;0.000\n";
        for (k, v) in [("Datenformatversion", "5.0"), ("Stationsnummer", "11"), ("Materialbezeichnung", "Probe A"), ("Kommentar", "Probelauf")] {
            for _ in 0..5 - (k == "Kommentar") as usize - (k == "Stationsnummer") as usize {
                s += &format!("{k};{v};0.000;0.000;0.000\n");
            }
        }
        s += "Parameter ENDE;**********;0.000;0.000;0.000\n";
        for i in 0..rows {
            s += &format!("17.08.2026;08:55:{:02}:{:03};140.622;{}.5;-0.059\n", i / 250, i % 250 * 4, i);
        }
        s
    }

    #[test]
    fn parameterblock_zwischen_kopf_und_daten() {
        for rows in [8, 30, 230, 5000] {
            let f = d(&pruefstand(rows, 0)).format;
            assert_eq!((f.header_row, f.unit_row, f.data_start, f.decimal), (Some(0), None, 21, b'.'), "{rows} Zeilen");
            let f = d(&pruefstand(rows, 6)).format;
            assert_eq!((f.header_row, f.data_start), (Some(6), 27), "{rows} Zeilen, Kopf in Zeile 7");
        }
        // Dasselbe ohne Zeitspalten
        let mut s = String::from("Weg;Kraft;Moment\nMaterial;Probe A;0.0\nDicke;0.1;0.0\nEnde;;\n");
        (0..50).for_each(|i| s += &format!("{i};{i}.5;{}\n", i * 2));
        let f = d(&s).format;
        assert_eq!((f.header_row, f.data_start), (Some(0), 4));
        // Unbekanntes Zeitformat: die gleichbleibende Gestalt genügt.
        let mut s = String::from("Zeit|Wert\nAnlage|7\nCharge|12\n");
        (0..50).for_each(|i| s += &format!("17#08#2026 - {:02}h{:02}|{i}\n", i / 60, i % 60));
        let f = d(&s).format;
        assert_eq!((f.delim, f.header_row, f.data_start), (b'|', Some(0), 3));
    }

    #[test]
    fn einzelne_fehler_in_den_daten() {
        let mut s = String::from("t;a;b\n");
        (0..50).for_each(|i| s += &format!("{i};{};{i}.5\n", if i == 3 { "Fehler".into() } else { i.to_string() }));
        let f = d(&s).format;
        assert_eq!((f.header_row, f.data_start), (Some(0), 1), "eine fehlerhafte Zeile verschiebt den Beginn nicht");
    }

    /// Je Kanal eine Zeit- und eine Wertspalte, der Kanalname steht in der Zeile „Name“.
    #[test]
    fn twincat_scope() {
        let mut s = String::from("Name\tversuch\t\r\nFile\t./a.csv\t\r\n\r\n");
        for (a, b) in [("Name", "dms"), ("SymbolComment", ""), ("SampleTime[ms]", "1"), ("Port", "851"), ("Unit", "(None)"), ("Unit Offset", "0")] {
            let n = |k: u32| if a == "Name" { format!("{b}{k}") } else { b.to_owned() };
            s += &format!("{a}\t{}\t{a}\t{}\r\n", n(1), n(2));
        }
        s += "\r\n";
        (0..50).for_each(|i| s += &format!("{i}\t{}\t{i}\t-{}\r\n", i * 3, i + 7));
        let f = d(&(s + "EOF\r\n")).format;
        assert_eq!((f.header_row, f.unit_row, f.data_start), (Some(3), Some(7), 10));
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
    fn einheit_im_namen() {
        assert_eq!(split_unit("Entfernung (mm)"), ("Entfernung".into(), "mm".into()));
        assert_eq!(split_unit("Last [N] "), ("Last".into(), "N".into()));
        for n in ["Kraft (gefiltert)", "(mm)", "Weg", "Weg ()"] {
            assert_eq!(split_unit(n), (n.to_owned(), String::new()));
        }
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
