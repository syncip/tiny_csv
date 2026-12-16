//! Formeln wie in einer Tabellenkalkulation: `=MITTELWERT(B22:B272)` oder `([Kraft] - 1,5) * 9,81`.
//!
//! Gerechnet wird spaltenweise. `[Name]` ist eine ganze Spalte, `B22` eine Zelle. Bezüge hängen
//! an der Zelle selbst und überstehen Einfügen, Löschen und Umbenennen.

use super::job::Progress;
use super::parse::{parse_num, parse_time};
use super::view::{ColSrc, RowSrc, View, VirtCol};
use crate::dsp;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Target {
    /// Index in `View::virt`
    Col(u32),
    Cell(RowSrc, ColSrc),
}

#[derive(Clone, PartialEq, Debug)]
pub enum Tok {
    Text(String),
    Col(ColSrc),
    /// `abs`: Zeile bzw. Spalte mit `$` festgehalten
    Cell { row: RowSrc, col: ColSrc, abs: (bool, bool) },
    /// Ziel wurde gelöscht
    Lost,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Calc {
    pub target: Target,
    pub toks: Vec<Tok>,
}

/// Spaltenbuchstaben wie in Excel: A, B, …, Z, AA, …
pub fn letters(mut c: usize) -> String {
    let mut s = vec![];
    loop {
        s.push(b'A' + (c % 26) as u8);
        if c < 26 {
            break;
        }
        c = c / 26 - 1;
    }
    s.reverse();
    String::from_utf8(s).unwrap()
}

/// Zellbereich wie `A22:Z500`, `A:Z` oder `C`: Spalten sowie erste und letzte Zeile (ab 1), falls angegeben.
pub fn parse_range(text: &str) -> Option<(Range<usize>, Option<u64>, Option<u64>)> {
    let t = text.trim().to_uppercase().replace("BIS", ":").replace(['-', '–', ';'], ":");
    let one = |t: &str| -> Option<(usize, Option<u64>)> {
        let t = t.trim().replace('$', "");
        let n = t.bytes().take_while(u8::is_ascii_uppercase).count();
        let col = t[..n].bytes().fold(0, |c, b| c * 26 + (b - b'A') as usize + 1);
        let row = if n == t.len() { None } else { Some(t[n..].trim().parse().ok().filter(|r| *r > 0)?) };
        (1..=4).contains(&n).then(|| (col - 1, row))
    };
    let (a, b) = t.split_once(':').unwrap_or((&t, &t));
    let (a, b) = (one(a)?, one(b)?);
    let rows = match (a.1, b.1) {
        (Some(x), Some(y)) => (Some(x.min(y)), Some(x.max(y))),
        r => r,
    };
    Some((a.0.min(b.0)..a.0.max(b.0) + 1, rows.0, rows.1))
}

/// Eindeutige Spaltennamen: doppelte erhalten „ #2“, „ #3“ …
pub struct Names {
    pub keys: Vec<String>,
    by_key: HashMap<String, usize>,
    pos: HashMap<ColSrc, usize>,
}

impl Names {
    pub fn new(v: &View) -> Self {
        let mut seen: HashMap<String, usize> = HashMap::new();
        let keys: Vec<String> = (0..v.n_cols())
            .map(|c| {
                let k = v.col_name(c).replace('[', "(").replace(']', ")");
                let n = seen.entry(k.clone()).or_insert(0);
                *n += 1;
                if *n > 1 { format!("{k} #{n}") } else { k }
            })
            .collect();
        Self {
            by_key: keys.iter().enumerate().rev().map(|(i, k)| (k.clone(), i)).collect(),
            pos: (0..keys.len()).map(|c| (v.col_src(c), c)).collect(),
            keys,
        }
    }

    pub fn find(&self, key: &str) -> Option<usize> {
        self.by_key.get(key.trim()).copied()
    }

    pub fn pos(&self, c: ColSrc) -> Option<usize> {
        self.pos.get(&c).copied()
    }

    /// Spaltenposition einer Zelle; in Metadatenzeilen gilt die ursprüngliche Folge.
    fn col(&self, v: &View, row: u64, c: ColSrc) -> Option<usize> {
        match c {
            ColSrc::Orig(i) if row < v.fmt.table_top() => Some(i as usize),
            c => self.pos(c),
        }
    }
}

pub(super) fn logical(v: &View, r: RowSrc) -> Option<u64> {
    match (&v.rows, r) {
        (Some(m), r) => m.logical(r),
        (None, RowSrc::Orig(r)) => Some(r),
        _ => None,
    }
}

// ---- Zerlegen ------------------------------------------------------------------------

#[derive(Clone, PartialEq, Debug)]
enum Lex {
    Num(f64),
    Name(String),
    Ref { row: u64, col: usize, abs: (bool, bool) },
    Ident(String),
    Op(&'static str),
    Lost,
}

const OPS: [&str; 15] = ["<=", ">=", "<>", "+", "-", "*", "/", "^", "(", ")", ";", ":", "<", ">", "="];
const LOST: &str = "#BEZUG!";

fn cell_ref(t: &str) -> Option<(Lex, usize)> {
    let b = t.as_bytes();
    let mut i = 0;
    let dollar = |i: &mut usize| {
        let d = b.get(*i) == Some(&b'$');
        *i += d as usize;
        d
    };
    let ac = dollar(&mut i);
    let a = i;
    let mut col = 0usize;
    while i - a < 4 && b.get(i).is_some_and(u8::is_ascii_alphabetic) {
        col = col * 26 + (b[i].to_ascii_uppercase() - b'A') as usize + 1;
        i += 1;
    }
    if i == a || i - a > 3 {
        return None;
    }
    let ar = dollar(&mut i);
    let n = b[i..].iter().take_while(|b| b.is_ascii_digit()).count();
    let row: u64 = t[i..i + n].parse().ok().filter(|r| *r > 0)?;
    i += n;
    // `log10(` ist eine Funktion, `A1x` kein Bezug.
    if t[i..].chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '(') {
        return None;
    }
    Some((Lex::Ref { row: row - 1, col: col - 1, abs: (ar, ac) }, i))
}

fn lex(text: &str) -> Result<Vec<(Lex, Range<usize>)>, String> {
    let mut out = vec![];
    let mut i = 0;
    while let Some(c) = text[i..].chars().next() {
        let rest = &text[i..];
        let (tok, n) = if c.is_whitespace() {
            i += c.len_utf8();
            continue;
        } else if rest.starts_with(LOST) {
            (Lex::Lost, LOST.len())
        } else if c == '[' {
            let n = rest.find(']').ok_or("] fehlt")?;
            (Lex::Name(rest[1..n].trim().to_owned()), n + 1)
        } else if let Some(r) = cell_ref(rest) {
            r
        } else if c.is_ascii_digit() || c == '.' || c == ',' {
            let b = rest.as_bytes();
            let mut n = 0;
            while let Some(&x) = b.get(n) {
                let digit = |k: usize| b.get(k).is_some_and(u8::is_ascii_digit);
                let exp = matches!(x, b'e' | b'E') && (digit(n + 1) || (matches!(b.get(n + 1), Some(b'+' | b'-')) && digit(n + 2)));
                let sign = matches!(x, b'+' | b'-') && n > 0 && matches!(b[n - 1], b'e' | b'E');
                if !(x.is_ascii_digit() || x == b'.' || x == b',' || exp || sign) {
                    break;
                }
                n += 1;
            }
            let t = rest[..n].replace(',', ".");
            (Lex::Num(t.parse().map_err(|_| format!("Ungültige Zahl „{}“", &rest[..n]))?), n)
        } else if c.is_alphabetic() {
            let n = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
            (Lex::Ident(rest[..n].to_lowercase()), n)
        } else if let Some(o) = OPS.iter().find(|o| rest.starts_with(**o)) {
            (Lex::Op(o), o.len())
        } else {
            return Err(format!("Unerwartetes Zeichen „{c}“"));
        };
        out.push((tok, i..i + n));
        i += n;
    }
    Ok(out)
}

/// Bindet die Bezüge einer eingegebenen Formel an Zellen und Spalten und prüft sie.
pub fn bind(v: &View, names: &Names, text: &str) -> Result<Vec<Tok>, String> {
    let text = text.trim();
    let text = text.strip_prefix('=').unwrap_or(text);
    parse(text, names)?;
    let mut out = vec![];
    let mut last = 0;
    for (l, r) in lex(text)? {
        let t = match l {
            Lex::Name(n) => Tok::Col(v.col_src(names.find(&n).unwrap())),
            Lex::Ref { row, col, abs } => {
                let src = v.row_src(row).filter(|_| col < names.keys.len());
                let src = src.ok_or_else(|| format!("Zelle {}{} gibt es nicht", letters(col), row + 1))?;
                Tok::Cell { row: src, col: v.cell_col(row, col), abs }
            }
            _ => continue,
        };
        out.push(Tok::Text(text[last..r.start].to_owned()));
        out.push(t);
        last = r.end;
    }
    out.push(Tok::Text(text[last..].to_owned()));
    Ok(out)
}

/// Formeltext (ohne `=`) mit den derzeit gültigen Namen und Zeilennummern.
pub fn render(v: &View, names: &Names, toks: &[Tok]) -> String {
    let mut s = String::new();
    for t in toks {
        match t {
            Tok::Text(t) => s += t,
            Tok::Col(c) => match names.pos(*c) {
                Some(i) => s += &format!("[{}]", names.keys[i]),
                None => s += LOST,
            },
            Tok::Cell { row, col, abs } => match logical(v, *row).and_then(|r| Some((r, names.col(v, r, *col)?))) {
                Some((r, c)) => {
                    let d = |on: bool| if on { "$" } else { "" };
                    s += &format!("{}{}{}{}", d(abs.1), letters(c), d(abs.0), r + 1);
                }
                None => s += LOST,
            },
            Tok::Lost => s += LOST,
        }
    }
    s
}

/// Formel für eine Zelle `rows` Zeilen tiefer: Bezüge ohne `$` wandern mit.
pub fn shifted(v: &View, names: &Names, toks: &[Tok], rows: u64) -> Vec<Tok> {
    let shift = |row: RowSrc, col: ColSrc, abs: (bool, bool)| {
        let r = logical(v, row)?;
        let c = names.col(v, r, col)?;
        let r = if abs.0 { r } else { r + rows };
        Some(Tok::Cell { row: v.row_src(r)?, col: v.cell_col(r, c), abs })
    };
    toks.iter()
        .map(|t| match t {
            Tok::Cell { row, col, abs } => shift(*row, *col, *abs).unwrap_or(Tok::Lost),
            t => t.clone(),
        })
        .collect()
}

/// Funktionen, die jede Zeile für sich rechnen
const ROWWISE: &[&str] = &[
    "abs", "wurzel", "sin", "cos", "tan", "arcsin", "arccos", "arctan", "arctan2", "exp", "ln", "log10", "runden", "ganzzahl", "vorzeichen", "potenz",
    "rest", "wenn", "und", "oder", "nicht", "wennleer", "begrenzen", "gueltig", "istleer", "grad", "bogenmass",
];

/// Macht aus der Formel der Zelle in Zeile `row` eine für die ganze Spalte `own`: `=H2*2` wird zu `[H]*2`.
/// Geht nur, wenn jede Zeile dasselbe für sich rechnet.
pub fn as_column(v: &View, names: &Names, toks: &[Tok], row: u64, own: ColSrc) -> Result<String, String> {
    let mut bad = None;
    parse(&render(v, names, toks), names)?.walk(&mut |e| {
        let Expr::Call(f, args) = e else { return };
        let each = matches!(*f, "min" | "max") && args.len() > 1;
        if !ROWWISE.contains(f) && !each {
            args.iter().for_each(|a| {
                a.walk(&mut |a| {
                    if matches!(a, Expr::Cells(..)) {
                        bad = Some(f.to_uppercase());
                    }
                })
            });
        }
    });
    if let Some(f) = bad {
        return Err(format!("{f} rechnet darin über einzelne Zellen."));
    }
    let mut out = vec![];
    for t in toks {
        match t {
            Tok::Cell { row: r, col, abs } if !abs.0 => {
                let at = logical(v, *r).ok_or(LOST)?;
                let col = names.col(v, at, *col).map(|c| v.col_src(c)).ok_or(LOST)?;
                if col == own {
                    return Err("Sie bezieht sich auf die eigene Spalte. Dafür gibt es KUMSUMME, VORHER und DIFF.".into());
                }
                if at == row {
                    out.push(Tok::Col(col));
                } else {
                    out.extend([Tok::Text("VORHER(".into()), Tok::Col(col), Tok::Text(format!("; {})", row as i64 - at as i64))]);
                }
            }
            Tok::Col(c) if *c == own => return Err("Sie bezieht sich auf die eigene Spalte.".into()),
            t => out.push(t.clone()),
        }
    }
    let text = render(v, names, &out);
    parse(&text, names).map_err(|_| "Sie enthält einen Zellbereich.".to_owned())?;
    Ok(text)
}

// ---- Syntax ----------------------------------------------------------------------------

#[derive(Debug)]
enum Expr {
    Num(f64),
    Row,
    Col(usize),
    /// Zeilen und Spalten; `bool`: als Bereich geschrieben
    Cells(Range<u64>, Range<usize>, bool),
    Neg(Box<Expr>),
    Bin(&'static str, Box<Expr>, Box<Expr>),
    Call(&'static str, Vec<Expr>),
}

/// Funktionsname, zweiter Name, kleinste und größte Zahl der Argumente
const FUNCS: &[(&str, &str, usize, usize)] = &[
    ("summe", "sum", 1, 99),
    ("mittelwert", "average", 1, 99),
    ("min", "min", 1, 99),
    ("max", "max", 1, 99),
    ("anzahl", "count", 1, 99),
    ("median", "median", 1, 99),
    ("stabw", "stdev", 1, 99),
    ("varianz", "var", 1, 99),
    ("spanne", "range", 1, 99),
    ("effektivwert", "rms", 1, 99),
    ("varkoeff", "cv", 1, 99),
    ("stdfehler", "sem", 1, 99),
    ("scheitelfaktor", "crest", 1, 99),
    ("schiefe", "skew", 1, 1),
    ("woelbung", "kurt", 1, 1),
    ("mad", "mad", 1, 1),
    ("bestimmtheit", "rsq", 2, 2),
    ("znorm", "zscore", 1, 1),
    ("norm", "normalize", 1, 1),
    ("begrenzen", "clip", 3, 3),
    ("gueltig", "valid", 3, 3),
    ("luecken", "interpolate", 1, 1),
    ("istleer", "isempty", 1, 1),
    ("grad", "degrees", 1, 1),
    ("bogenmass", "radians", 1, 1),
    ("savgol", "savitzky", 2, 3),
    ("expglatt", "ewma", 2, 2),
    ("hampel", "despike", 2, 3),
    ("trendfrei", "detrend", 1, 1),
    ("gleitstabw", "rollstd", 2, 2),
    ("gleitmin", "rollmin", 2, 2),
    ("gleitmax", "rollmax", 2, 2),
    ("gleiteff", "rollrms", 2, 2),
    ("bandpass", "bandpass", 4, 5),
    ("bandsperre", "bandstop", 4, 5),
    ("erster", "first", 1, 1),
    ("letzter", "last", 1, 1),
    ("quantil", "percentile", 2, 2),
    ("steigung", "slope", 2, 2),
    ("achsenabschnitt", "intercept", 2, 2),
    ("korrel", "correl", 2, 2),
    ("abs", "betrag", 1, 1),
    ("wurzel", "sqrt", 1, 1),
    ("sin", "sin", 1, 1),
    ("cos", "cos", 1, 1),
    ("tan", "tan", 1, 1),
    ("arcsin", "asin", 1, 1),
    ("arccos", "acos", 1, 1),
    ("arctan", "atan", 1, 1),
    ("arctan2", "atan2", 2, 2),
    ("exp", "exp", 1, 1),
    ("ln", "ln", 1, 1),
    ("log10", "log", 1, 1),
    ("runden", "round", 1, 2),
    ("ganzzahl", "floor", 1, 1),
    ("vorzeichen", "sign", 1, 1),
    ("potenz", "power", 2, 2),
    ("rest", "mod", 2, 2),
    ("wenn", "if", 3, 3),
    ("und", "and", 1, 99),
    ("oder", "or", 1, 99),
    ("nicht", "not", 1, 1),
    ("wennleer", "ifempty", 2, 2),
    ("vorher", "lag", 1, 2),
    ("diff", "differenz", 1, 1),
    ("kumsumme", "cumsum", 1, 1),
    ("ableitung", "derivative", 2, 2),
    ("integral", "integral", 2, 2),
    ("glatt", "smooth", 2, 2),
    ("medianfilter", "medfilt", 2, 2),
    ("tiefpass", "lowpass", 3, 4),
    ("hochpass", "highpass", 3, 4),
];

/// Für die Hilfe in der Oberfläche: Einfügetext und Erklärung.
pub const HELP: &[(&str, &[(&str, &str)])] = &[
    ("Kennwerte", &[
        ("SUMME([Spalte])", "Auch über Bereiche: SUMME(B22:B100)"),
        ("MITTELWERT([Spalte])", "Arithmetisches Mittel"),
        ("MIN([Spalte])", "Mit mehreren Spalten zeilenweise: MIN([A]; [B])"),
        ("MAX([Spalte])", "Mit mehreren Spalten zeilenweise: MAX([A]; [B])"),
        ("MEDIAN([Spalte])", "Mittlerer Wert"),
        ("STABW([Spalte])", "Standardabweichung der Stichprobe"),
        ("SPANNE([Spalte])", "Maximum minus Minimum"),
        ("EFFEKTIVWERT([Spalte])", "Quadratischer Mittelwert (RMS)"),
        ("ANZAHL([Spalte])", "Zahl der gültigen Werte"),
        ("QUANTIL([Spalte]; 0,95)", "Anteil zwischen 0 und 1"),
        ("STEIGUNG([Y]; [X])", "Ausgleichsgerade, dazu ACHSENABSCHNITT([Y]; [X])"),
        ("BESTIMMTHEIT([Y]; [X])", "Bestimmtheitsmaß R² der Ausgleichsgeraden"),
        ("KORREL([A]; [B])", "Korrelationskoeffizient"),
    ]),
    ("Streuung und Verteilung", &[
        ("VARIANZ([Spalte])", "Quadrat der Standardabweichung"),
        ("VARKOEFF([Spalte])", "Standardabweichung geteilt durch den Betrag des Mittelwerts"),
        ("STDFEHLER([Spalte])", "Standardfehler des Mittelwerts: STABW / WURZEL(ANZAHL)"),
        ("MAD([Spalte])", "Median der Abweichungen vom Median. Unempfindlich gegen Ausreißer."),
        ("SCHIEFE([Spalte])", "0 bei symmetrischer Verteilung, positiv bei langem Ausläufer nach oben"),
        ("WOELBUNG([Spalte])", "0 bei Normalverteilung, größer bei vielen Ausreißern (Exzess)"),
        ("SCHEITELFAKTOR([Spalte])", "Größter Betrag geteilt durch den Effektivwert, z. B. bei Schwingungen"),
        ("ZNORM([Spalte])", "Abstand vom Mittelwert in Standardabweichungen"),
        ("NORM([Spalte])", "Auf den Bereich 0 bis 1 gebracht"),
    ]),
    ("Glätten und Filtern", &[
        ("GLATT([Spalte]; 11)", "Gleitender Mittelwert über 11 Werte"),
        ("SAVGOL([Spalte]; 21; 3)", "Savitzky-Golay: glättet und erhält Spitzen besser. Fenster, Grad"),
        ("EXPGLATT([Spalte]; 0,2)", "Exponentielle Glättung. Gewicht des neuen Werts"),
        ("MEDIANFILTER([Spalte]; 5)", "Gleitender Median, entfernt einzelne Ausreißer"),
        ("HAMPEL([Spalte]; 11; 3)", "Ersetzt nur Ausreißer durch den Median. Fenster, Schwelle in Streuungen"),
        ("TIEFPASS([Spalte]; 10; 1000)", "Grenzfrequenz, Abtastrate, optional Ordnung"),
        ("HOCHPASS([Spalte]; 1; 1000)", "Grenzfrequenz, Abtastrate, optional Ordnung"),
        ("BANDPASS([Spalte]; 1; 10; 1000)", "Untere und obere Grenzfrequenz, Abtastrate, optional Ordnung"),
        ("BANDSPERRE([Spalte]; 45; 55; 1000)", "Sperrt z. B. Netzbrummen. Grenzfrequenzen, Abtastrate, optional Ordnung"),
        ("TRENDFREI([Spalte])", "Zieht die Ausgleichsgerade ab"),
    ]),
    ("Gleitende Kennwerte", &[
        ("GLEITSTABW([Spalte]; 101)", "Standardabweichung über 101 Werte um jede Zeile"),
        ("GLEITEFF([Spalte]; 101)", "Effektivwert über 101 Werte um jede Zeile"),
        ("GLEITMIN([Spalte]; 101)", "Kleinster Wert im Fenster, untere Hüllkurve"),
        ("GLEITMAX([Spalte]; 101)", "Größter Wert im Fenster, obere Hüllkurve"),
    ]),
    ("Ungültige Werte", &[
        ("WENNLEER([Spalte]; 0)", "Ersatz für leere oder nicht lesbare Werte"),
        ("LUECKEN([Spalte])", "Füllt Lücken mit einer Geraden zwischen den gültigen Nachbarn"),
        ("GUELTIG([Spalte]; -100; 100)", "Werte außerhalb der Grenzen gelten als leer, z. B. −999 bei Aussetzern"),
        ("BEGRENZEN([Spalte]; -100; 100)", "Setzt Werte außerhalb auf die Grenze"),
        ("ISTLEER([Spalte])", "1 bei leeren oder nicht lesbaren Werten, sonst 0"),
    ]),
    ("Verlauf", &[
        ("VORHER([Spalte]; 1)", "Wert n Zeilen darüber"),
        ("DIFF([Spalte])", "Differenz zur Zeile darüber"),
        ("KUMSUMME([Spalte])", "Laufende Summe"),
        ("ABLEITUNG([Y]; [X])", "Steigung von Y über X"),
        ("INTEGRAL([Y]; [X])", "Laufendes Integral (Trapezregel)"),
    ]),
    ("Rechnen", &[
        ("WENN([Spalte] > 10; 1; 0)", "Vergleiche: = <> < > <= >="),
        ("UND([A] > 1; [B] < 5)", "Ebenso ODER, NICHT"),
        ("RUNDEN([Spalte]; 2)", "Auf zwei Nachkommastellen"),
        ("ABS([Spalte])", "Weitere: WURZEL EXP LN LOG10 SIN COS TAN ARCTAN2 REST POTENZ"),
        ("GRAD([Spalte])", "Bogenmaß in Grad, umgekehrt BOGENMASS"),
        ("ZEILE", "Laufende Nummer der Datenzeile"),
        ("NV", "Leerer Wert, z. B. WENN([A] > 5; [A]; NV)"),
    ]),
];

struct Parser<'a> {
    t: Vec<(Lex, Range<usize>)>,
    i: usize,
    names: &'a Names,
    depth: usize,
}

fn parse(text: &str, names: &Names) -> Result<Expr, String> {
    let mut p = Parser { t: lex(text)?, i: 0, names, depth: 0 };
    let e = p.compare()?;
    match p.t.get(p.i) {
        None => Ok(e),
        Some((_, r)) => Err(format!("Unerwartet: „{}“", &text[r.clone()])),
    }
}

impl Parser<'_> {
    fn eat(&mut self, set: &[&str]) -> Option<&'static str> {
        match self.t.get(self.i) {
            Some((Lex::Op(o), _)) if set.contains(o) => {
                self.i += 1;
                Some(o)
            }
            _ => None,
        }
    }

    fn close(&mut self) -> Result<(), String> {
        self.eat(&[")"]).map(|_| ()).ok_or_else(|| "Schließende Klammer fehlt. Argumente trennt ein Semikolon.".into())
    }

    fn deeper(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > 100 { Err("Formel ist zu tief verschachtelt".into()) } else { Ok(()) }
    }

    fn chain(&mut self, ops: &[&str], next: fn(&mut Self) -> Result<Expr, String>) -> Result<Expr, String> {
        let mut a = next(self)?;
        let mut n = 0;
        while let Some(o) = self.eat(ops) {
            n += 1;
            if n > 1000 {
                return Err("Formel ist zu lang".into());
            }
            a = Expr::Bin(o, Box::new(a), Box::new(next(self)?));
        }
        Ok(a)
    }

    fn compare(&mut self) -> Result<Expr, String> {
        self.deeper()?;
        let e = self.chain(&["=", "<>", "<", ">", "<=", ">="], Self::sum);
        self.depth -= 1;
        e
    }

    fn sum(&mut self) -> Result<Expr, String> {
        self.chain(&["+", "-"], Self::product)
    }

    fn product(&mut self) -> Result<Expr, String> {
        self.chain(&["*", "/"], Self::unary)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        let mut neg = false;
        while let Some(o) = self.eat(&["+", "-"]) {
            neg ^= o == "-";
        }
        let mut a = self.atom()?;
        if self.eat(&["^"]).is_some() {
            self.deeper()?;
            a = Expr::Bin("^", Box::new(a), Box::new(self.unary()?));
            self.depth -= 1;
        }
        Ok(if neg { Expr::Neg(Box::new(a)) } else { a })
    }

    fn atom(&mut self) -> Result<Expr, String> {
        let Some((l, _)) = self.t.get(self.i).cloned() else { return Err("Formel ist unvollständig".into()) };
        self.i += 1;
        match l {
            Lex::Num(v) => Ok(Expr::Num(v)),
            Lex::Lost => Err("Ein Bezug zeigt auf eine gelöschte Zelle oder Spalte".into()),
            Lex::Name(n) => self.names.find(&n).map(Expr::Col).ok_or_else(|| format!("Spalte „{n}“ gibt es nicht")),
            Lex::Ref { row, col, .. } => {
                if self.eat(&[":"]).is_none() {
                    return Ok(Expr::Cells(row..row + 1, col..col + 1, false));
                }
                let next = self.t.get(self.i).map(|t| &t.0);
                let Some(&Lex::Ref { row: r, col: c, .. }) = next else { return Err("Nach „:“ fehlt eine Zelle".into()) };
                self.i += 1;
                Ok(Expr::Cells(row.min(r)..row.max(r) + 1, col.min(c)..col.max(c) + 1, true))
            }
            Lex::Op("(") => {
                let e = self.compare()?;
                self.close()?;
                Ok(e)
            }
            Lex::Op(o) => Err(format!("Unerwartet: „{o}“")),
            Lex::Ident(n) if n == "pi" => {
                if self.eat(&["("]).is_some() {
                    self.close()?;
                }
                Ok(Expr::Num(std::f64::consts::PI))
            }
            Lex::Ident(n) if n == "zeile" => Ok(Expr::Row),
            Lex::Ident(n) if n == "nv" => Ok(Expr::Num(f64::NAN)),
            Lex::Ident(n) => {
                let f = FUNCS.iter().find(|f| f.0 == n || f.1 == n);
                let f = f.ok_or_else(|| format!("Unbekannt: „{n}“. Spaltennamen gehören in [ ]."))?;
                self.eat(&["("]).ok_or_else(|| format!("Nach „{n}“ fehlt ("))?;
                let mut args = vec![self.compare()?];
                while self.eat(&[";"]).is_some() {
                    args.push(self.compare()?);
                }
                self.close()?;
                if args.len() < f.2 || args.len() > f.3 {
                    let n_args = if f.2 == f.3 { f.2.to_string() } else { format!("{} bis {}", f.2, f.3) };
                    return Err(format!("„{n}“ erwartet {n_args} Argumente, getrennt durch Semikolon"));
                }
                Ok(Expr::Call(f.0, args))
            }
        }
    }
}

impl Expr {
    fn walk(&self, f: &mut dyn FnMut(&Expr)) {
        f(self);
        match self {
            Expr::Neg(a) => a.walk(f),
            Expr::Bin(_, a, b) => {
                a.walk(f);
                b.walk(f);
            }
            Expr::Call(_, a) => a.iter().for_each(|a| a.walk(f)),
            _ => {}
        }
    }
}

// ---- Rechnen ---------------------------------------------------------------------------

#[derive(Clone)]
enum Val {
    S(f64),
    V(Arc<Vec<f64>>),
}

struct Ctx<'a> {
    v: &'a View,
    cols: &'a HashMap<usize, Arc<Vec<f64>>>,
}

const UNEQUAL: &str = "Die Bereiche sind verschieden groß";

fn map(a: Val, f: impl Fn(f64) -> f64 + Sync) -> Val {
    match a {
        Val::S(a) => Val::S(f(a)),
        Val::V(a) => Val::V(Arc::new(a.par_iter().with_min_len(4096).map(|x| f(*x)).collect())),
    }
}

fn zip(a: Val, b: Val, f: impl Fn(f64, f64) -> f64 + Sync) -> Result<Val, String> {
    Ok(match (a, b) {
        (a, Val::S(b)) => map(a, |a| f(a, b)),
        (Val::S(a), b) => map(b, |b| f(a, b)),
        (Val::V(a), Val::V(b)) if a.len() == b.len() => {
            Val::V(Arc::new(a.par_iter().with_min_len(4096).zip(&b[..]).map(|(a, b)| f(*a, *b)).collect()))
        }
        _ => return Err(UNEQUAL.into()),
    })
}

fn truth(b: bool, nan: bool) -> f64 {
    if nan { f64::NAN } else { b as u8 as f64 }
}

/// Laufende Kennwerte; Teilergebnisse lassen sich verbinden.
#[derive(Clone)]
struct Stats {
    n: f64,
    mean: f64,
    m2: f64,
    lo: f64,
    hi: f64,
    sum: f64,
    sq: f64,
}

impl Default for Stats {
    fn default() -> Self {
        Self { n: 0.0, mean: 0.0, m2: 0.0, lo: f64::INFINITY, hi: f64::NEG_INFINITY, sum: 0.0, sq: 0.0 }
    }
}

impl Stats {
    fn of(y: &[f64]) -> Self {
        let mut s = Self::default();
        y.iter().for_each(|v| s.add(*v));
        s
    }

    fn add(&mut self, v: f64) {
        if !v.is_finite() {
            return;
        }
        self.n += 1.0;
        let d = v - self.mean;
        self.mean += d / self.n;
        self.m2 += d * (v - self.mean);
        self.sum += v;
        self.sq += v * v;
        (self.lo, self.hi) = (self.lo.min(v), self.hi.max(v));
    }

    fn join(&mut self, o: Self) {
        if o.n == 0.0 {
            return;
        }
        let (n, d) = (self.n + o.n, o.mean - self.mean);
        self.m2 += o.m2 + d * d * self.n * o.n / n;
        self.mean += d * o.n / n;
        (self.n, self.sum, self.sq) = (n, self.sum + o.sum, self.sq + o.sq);
        (self.lo, self.hi) = (self.lo.min(o.lo), self.hi.max(o.hi));
    }

    /// `None`, wenn der Kennwert alle Werte zugleich braucht
    fn get(&self, name: &str) -> Option<f64> {
        let var = if self.n > 1.0 { self.m2 / (self.n - 1.0) } else { f64::NAN };
        let rms = (self.sq / self.n).sqrt();
        Some(match name {
            "summe" => self.sum,
            "anzahl" => self.n,
            "median" => return None,
            _ if self.n == 0.0 => f64::NAN,
            "mittelwert" => self.mean,
            "min" => self.lo,
            "max" => self.hi,
            "varianz" => var,
            "stabw" => var.sqrt(),
            "spanne" => self.hi - self.lo,
            "effektivwert" => rms,
            "varkoeff" => var.sqrt() / self.mean.abs(),
            "stdfehler" => (var / self.n).sqrt(),
            "scheitelfaktor" => self.hi.max(-self.lo) / rms,
            _ => return None,
        })
    }
}

/// Kennwerte über beliebig viele Spalten und Bereiche
const AGGREGATES: [&str; 13] = [
    "summe",
    "mittelwert",
    "min",
    "max",
    "anzahl",
    "median",
    "stabw",
    "varianz",
    "spanne",
    "effektivwert",
    "varkoeff",
    "stdfehler",
    "scheitelfaktor",
];

/// Kennwert über alle gültigen Werte.
fn aggregate(name: &str, vals: &[Val]) -> f64 {
    fn slice(v: &Val) -> &[f64] {
        match v {
            Val::S(x) => std::slice::from_ref(x),
            Val::V(x) => &x[..],
        }
    }
    let all = || vals.iter().flat_map(slice).copied();
    let mut s = Stats::default();
    all().for_each(|v| s.add(v));
    s.get(name).unwrap_or_else(|| quantile(all().collect(), 0.5))
}

/// Kennwert und Spalte, wenn die Formel nur daraus besteht, z. B. `SUMME([Kraft])`
fn plain(e: &Expr) -> Option<(&'static str, usize)> {
    match e {
        Expr::Call(f, a) if AGGREGATES.contains(f) => match a[..] {
            [Expr::Col(c)] => Some((f, c)),
            _ => None,
        },
        _ => None,
    }
}

/// Berechnet viele Kennwerte (Formel, Kennwert, Spalte), ohne alle Spalten zugleich im Speicher zu halten.
fn aggregates(v: &View, list: &[(usize, &'static str, usize)], out: &mut HashMap<usize, f64>, p: &Progress) -> Option<()> {
    let cols = |median: bool| {
        let mut c: Vec<usize> = list.iter().filter(|x| (x.1 == "median") == median).map(|x| x.2).collect();
        c.sort_unstable();
        c.dedup();
        c
    };
    let (quick, full) = (cols(false), cols(true));
    let n = v.n_data_rows().max(1);
    // Je Durchlauf 1 bis 4 GB an Werten; sie liegen kurz doppelt im Speicher.
    let free = if full.is_empty() { 0 } else {
        sysinfo::System::new().map_or(0, |mut s| {
            s.refresh_memory();
            s.available_memory()
        })
    };
    let batch = ((free / 6).clamp(1 << 30, 4 << 30) / 8 / n).max(1) as usize;
    let passes = !quick.is_empty() as u64 + full.len().div_ceil(batch) as u64;
    p.total.fetch_max(p.done.load(Relaxed) + passes * n, Relaxed);
    if !quick.is_empty() {
        let stats = v.fold(&quick, p, Stats::add, Stats::join)?;
        for (i, f, c) in list.iter().filter(|x| x.1 != "median") {
            out.insert(*i, stats[quick.binary_search(c).unwrap()].get(f).unwrap_or(f64::NAN));
        }
    }
    for part in full.chunks(batch) {
        let vals: Vec<f64> = v.extract(part, p)?.into_par_iter().map(|x| quantile(x, 0.5)).collect();
        for (i, _, c) in list.iter().filter(|x| x.1 == "median") {
            if let Ok(k) = part.binary_search(c) {
                out.insert(*i, vals[k]);
            }
        }
    }
    Some(())
}

/// Gleitende Auswertung über `window` Werte um jede Zeile. Lücken zählen nicht mit und bleiben Lücken.
fn rolling(y: &[f64], window: usize, name: &str) -> Vec<f64> {
    let (h, n) = (window / 2, y.len());
    let gap = |i: usize, v: f64| if y[i].is_finite() { v } else { f64::NAN };
    if name == "gleitstabw" {
        let mean = Stats::of(y).mean;
        let mut sums = vec![(0.0, 0.0, 0.0); n + 1];
        for i in 0..n {
            let (d, a) = (y[i] - mean, sums[i]); // Abstand zum Mittel hält die Summen klein
            sums[i + 1] = if d.is_finite() { (a.0 + 1.0, a.1 + d, a.2 + d * d) } else { a };
        }
        return (0..n)
            .map(|i| {
                let (a, b) = (sums[i.saturating_sub(h)], sums[(i + h + 1).min(n)]);
                let (k, s, q): (f64, f64, f64) = (b.0 - a.0, b.1 - a.1, b.2 - a.2);
                gap(i, if k > 1.0 { ((q - s * s / k) / (k - 1.0)).max(0.0).sqrt() } else { f64::NAN })
            })
            .collect();
    }
    // Kandidaten in fallender Güte: vorne steht immer das Extrem des Fensters.
    let sign = if name == "gleitmin" { -1.0 } else { 1.0 };
    let mut q = std::collections::VecDeque::<usize>::new();
    let mut next = 0;
    (0..n)
        .map(|i| {
            while next < (i + h + 1).min(n) {
                if y[next].is_finite() {
                    while q.back().is_some_and(|&k| sign * y[k] <= sign * y[next]) {
                        q.pop_back();
                    }
                    q.push_back(next);
                }
                next += 1;
            }
            while q.front().is_some_and(|&k| k + h < i) {
                q.pop_front();
            }
            gap(i, q.front().map_or(f64::NAN, |&k| y[k]))
        })
        .collect()
}

fn quantile(mut v: Vec<f64>, p: f64) -> f64 {
    v.retain(|x| x.is_finite());
    if v.is_empty() || !(0.0..=1.0).contains(&p) {
        return f64::NAN;
    }
    let at = p * (v.len() - 1) as f64;
    let (_, a, rest) = v.select_nth_unstable_by(at as usize, f64::total_cmp);
    let a = *a;
    let b = rest.iter().copied().fold(f64::INFINITY, f64::min);
    if at.fract() > 0.0 && b.is_finite() { a + (b - a) * at.fract() } else { a }
}

/// Steigung, Achsenabschnitt und Korrelation von y über x.
fn regression(y: &[f64], x: &[f64]) -> [f64; 3] {
    let ok = || x.iter().zip(y).filter(|(x, y)| x.is_finite() && y.is_finite());
    let n = ok().count() as f64;
    let (mx, my) = ok().fold((0.0, 0.0), |s, (x, y)| (s.0 + x / n, s.1 + y / n));
    let (xx, xy, yy) = ok().fold((0.0, 0.0, 0.0), |s, (x, y)| {
        let (a, b) = (x - mx, y - my);
        (s.0 + a * a, s.1 + a * b, s.2 + b * b)
    });
    [xy / xx, my - xy / xx * mx, xy / (xx * yy).sqrt()]
}

impl Ctx<'_> {
    fn eval(&self, e: &Expr) -> Result<Val, String> {
        Ok(match e {
            Expr::Num(v) => Val::S(*v),
            Expr::Row => Val::V(Arc::new((1..=self.v.n_data_rows()).map(|i| i as f64).collect())),
            Expr::Col(c) => Val::V(self.cols.get(c).cloned().ok_or("Spalte konnte nicht gelesen werden")?),
            Expr::Cells(r, c, range) => {
                if r.end > self.v.n_rows() || c.end > self.v.n_cols() {
                    return Err("Der Bezug liegt außerhalb der Tabelle".into());
                }
                if (r.end - r.start).saturating_mul(c.len() as u64) > 50_000_000 {
                    return Err("Der Bereich ist zu groß. Nimm [Spaltenname].".into());
                }
                let v = self.v.cell_values(r.clone(), c.clone());
                if *range { Val::V(Arc::new(v)) } else { Val::S(v[0]) }
            }
            Expr::Neg(a) => map(self.eval(a)?, |a| -a),
            Expr::Bin(op, a, b) => {
                let (a, b) = (self.eval(a)?, self.eval(b)?);
                let cmp = |f: fn(&f64, &f64) -> bool| move |a: f64, b: f64| truth(f(&a, &b), a.is_nan() || b.is_nan());
                match *op {
                    "+" => zip(a, b, |a, b| a + b),
                    "-" => zip(a, b, |a, b| a - b),
                    "*" => zip(a, b, |a, b| a * b),
                    "/" => zip(a, b, |a, b| a / b),
                    "^" => zip(a, b, f64::powf),
                    "=" => zip(a, b, cmp(f64::eq)),
                    "<>" => zip(a, b, cmp(f64::ne)),
                    "<" => zip(a, b, cmp(f64::lt)),
                    ">" => zip(a, b, cmp(f64::gt)),
                    "<=" => zip(a, b, cmp(f64::le)),
                    _ => zip(a, b, cmp(f64::ge)),
                }?
            }
            Expr::Call(name, args) => self.call(name, args)?,
        })
    }

    fn call(&self, name: &str, args: &[Expr]) -> Result<Val, String> {
        let ranges = args.iter().any(|a| matches!(a, Expr::Cells(_, _, true)));
        let vals: Vec<Val> = args.iter().map(|a| self.eval(a)).collect::<Result<_, _>>()?;
        let one = || vals[0].clone();
        let scalar = |i: usize| match &vals[i] {
            Val::S(v) if v.is_finite() => Ok(*v),
            _ => Err(format!("„{name}“: Argument {} muss eine einzelne Zahl sein", i + 1)),
        };
        let list = |i: usize| match &vals[i] {
            Val::V(v) => Ok(v.clone()),
            Val::S(_) => Err(format!("„{name}“: Argument {} muss eine Spalte oder ein Bereich sein", i + 1)),
        };
        let window = |i: usize| scalar(i).map(|v| v.clamp(1.0, 10_000_000.0) as usize);
        let pair = || {
            let (a, b) = (list(0)?, list(1)?);
            if a.len() == b.len() { Ok((a, b)) } else { Err(UNEQUAL.to_owned()) }
        };
        let filter = |x: &[f64], y: Arc<Vec<f64>>, s: dsp::Step, rate: f64| {
            let mut y = (*y).clone();
            dsp::apply(x, &mut y, &[s], rate).map(|()| Val::V(Arc::new(y)))
        };
        let fold = |f: fn(f64, f64) -> f64| vals[1..].iter().try_fold(one(), |a, b| zip(a, b.clone(), f));
        Ok(match name {
            "min" if args.len() > 1 && !ranges => fold(f64::min)?,
            "max" if args.len() > 1 && !ranges => fold(f64::max)?,
            _ if AGGREGATES.contains(&name) => Val::S(aggregate(name, &vals)),
            "schiefe" | "woelbung" => {
                let y = list(0)?;
                let s = Stats::of(&y);
                let m = |k: i32| y.iter().filter(|v| v.is_finite()).map(|v| (v - s.mean).powi(k)).sum::<f64>() / s.n;
                Val::S(if name == "schiefe" { m(3) / m(2).powf(1.5) } else { m(4) / m(2).powi(2) - 3.0 })
            }
            "mad" => {
                let y = list(0)?;
                let mid = quantile(y.to_vec(), 0.5);
                Val::S(quantile(y.iter().map(|v| (v - mid).abs()).collect(), 0.5))
            }
            "znorm" | "norm" => {
                let s = Stats::of(&list(0)?);
                let (a, b) = if name == "norm" { (s.lo, s.hi - s.lo) } else { (s.mean, s.get("stabw").unwrap_or(f64::NAN)) };
                map(one(), |v| (v - a) / b)
            }
            "begrenzen" | "gueltig" => {
                let (a, b) = (scalar(1)?, scalar(2)?);
                if a > b {
                    return Err(format!("„{name}“: Die untere Grenze steht zuerst"));
                }
                let keep = |v: f64| if v >= a && v <= b { v } else { f64::NAN };
                if name == "begrenzen" { map(one(), |v| v.clamp(a, b)) } else { map(one(), keep) }
            }
            "luecken" => {
                let mut y = list(0)?.to_vec();
                dsp::fill_gaps(&mut y);
                Val::V(Arc::new(y))
            }
            "istleer" => map(one(), |v| v.is_nan() as u8 as f64),
            "grad" => map(one(), f64::to_degrees),
            "bogenmass" => map(one(), f64::to_radians),
            "savgol" => {
                let order = if args.len() > 2 { scalar(2)?.clamp(1.0, 6.0) as usize } else { 3 };
                filter(&[], list(0)?, dsp::Step::SavGol { window: window(1)?.min(10_001), order }, f64::NAN)?
            }
            "expglatt" => filter(&[], list(0)?, dsp::Step::Exponential(scalar(1)?), f64::NAN)?,
            "hampel" => {
                let sigma = if args.len() > 2 { scalar(2)? } else { 3.0 };
                filter(&[], list(0)?, dsp::Step::Hampel { window: window(1)?, sigma }, f64::NAN)?
            }
            "trendfrei" => {
                let y = list(0)?;
                let x: Vec<f64> = (0..y.len()).map(|i| i as f64).collect();
                filter(&x, y, dsp::Step::Detrend, f64::NAN)?
            }
            "gleiteff" => filter(&[], list(0)?, dsp::Step::Rms(window(1)?), f64::NAN)?,
            "gleitstabw" | "gleitmin" | "gleitmax" => Val::V(Arc::new(rolling(&list(0)?, window(1)?, name))),
            "bandpass" | "bandsperre" => {
                let order = if args.len() > 4 { scalar(4)?.clamp(1.0, 8.0) as usize } else { 2 };
                let (lo, hi) = (scalar(1)?, scalar(2)?);
                let s = if name == "bandpass" { dsp::Step::Bandpass { lo, hi, order } } else { dsp::Step::Bandstop { lo, hi, order } };
                filter(&[], list(0)?, s, scalar(3)?)?
            }
            "erster" => Val::S(list(0)?.iter().copied().find(|v| v.is_finite()).unwrap_or(f64::NAN)),
            "letzter" => Val::S(list(0)?.iter().copied().rfind(|v| v.is_finite()).unwrap_or(f64::NAN)),
            "quantil" => Val::S(quantile(list(0)?.to_vec(), scalar(1)?)),
            "steigung" | "achsenabschnitt" | "korrel" | "bestimmtheit" => {
                let (y, x) = pair()?;
                let [a, b, r] = regression(&y, &x);
                Val::S(match name {
                    "steigung" => a,
                    "achsenabschnitt" => b,
                    "bestimmtheit" => r * r,
                    _ => r,
                })
            }
            "abs" => map(one(), f64::abs),
            "wurzel" => map(one(), f64::sqrt),
            "sin" => map(one(), f64::sin),
            "cos" => map(one(), f64::cos),
            "tan" => map(one(), f64::tan),
            "arcsin" => map(one(), f64::asin),
            "arccos" => map(one(), f64::acos),
            "arctan" => map(one(), f64::atan),
            "arctan2" => fold(f64::atan2)?,
            "exp" => map(one(), f64::exp),
            "ln" => map(one(), f64::ln),
            "log10" => map(one(), f64::log10),
            "runden" => {
                let k = 10f64.powi(if args.len() > 1 { scalar(1)?.clamp(-15.0, 15.0) as i32 } else { 0 });
                map(one(), |v| (v * k).round() / k)
            }
            "ganzzahl" => map(one(), f64::floor),
            "vorzeichen" => map(one(), |v| if v == 0.0 { 0.0 } else { v.signum() }),
            "potenz" => fold(f64::powf)?,
            "rest" => fold(f64::rem_euclid)?,
            "und" => fold(|a, b| truth(a != 0.0 && b != 0.0, a.is_nan() || b.is_nan()))?,
            "oder" => fold(|a, b| truth(a != 0.0 || b != 0.0, a.is_nan() || b.is_nan()))?,
            "nicht" => map(one(), |a| truth(a == 0.0, a.is_nan())),
            "wennleer" => fold(|a, b| if a.is_nan() { b } else { a })?,
            "wenn" => {
                let at = |v: &Val, i: usize| match v {
                    Val::S(x) => *x,
                    Val::V(x) => x[i],
                };
                let pick = |i: usize| {
                    let c = at(&vals[0], i);
                    if c.is_nan() { f64::NAN } else { at(&vals[if c != 0.0 { 1 } else { 2 }], i) }
                };
                let sizes: Vec<usize> = vals.iter().filter_map(|v| if let Val::V(v) = v { Some(v.len()) } else { None }).collect();
                match sizes[..] {
                    [] => Val::S(pick(0)),
                    [n, ..] if sizes.iter().all(|s| *s == n) => {
                        Val::V(Arc::new((0..n).into_par_iter().with_min_len(4096).map(pick).collect()))
                    }
                    _ => return Err(UNEQUAL.into()),
                }
            }
            "vorher" | "diff" => {
                let y = list(0)?;
                let k = if args.len() > 1 { scalar(1)? as i64 } else { 1 };
                let prev = |i: usize| usize::try_from(i as i64 - k).ok().and_then(|j| y.get(j)).copied().unwrap_or(f64::NAN);
                Val::V(Arc::new((0..y.len()).map(|i| if name == "diff" { y[i] - prev(i) } else { prev(i) }).collect()))
            }
            "kumsumme" => {
                let mut s = 0.0;
                let y = list(0)?;
                let sums = y.iter().map(|v| {
                    if v.is_finite() {
                        s += v;
                    }
                    s
                });
                Val::V(Arc::new(sums.collect()))
            }
            "ableitung" | "integral" => {
                let (y, x) = pair()?;
                filter(&x, y, if name == "ableitung" { dsp::Step::Derivative } else { dsp::Step::Integral }, f64::NAN)?
            }
            "glatt" => filter(&[], list(0)?, dsp::Step::MovingAvg(window(1)?), f64::NAN)?,
            "medianfilter" => filter(&[], list(0)?, dsp::Step::Median(window(1)?), f64::NAN)?,
            _ => {
                let order = if args.len() > 3 { scalar(3)?.clamp(1.0, 8.0) as usize } else { 4 };
                let hz = scalar(1)?;
                let s = if name == "tiefpass" { dsp::Step::Lowpass { hz, order } } else { dsp::Step::Highpass { hz, order } };
                filter(&[], list(0)?, s, scalar(2)?)?
            }
        })
    }
}

/// Verteilt Werte der Datenzeilen auf die Originalzeilen.
pub fn virt_col(v: &View, name: &str, unit: &str, vals: &[f64]) -> VirtCol {
    let mut col = VirtCol { name: name.into(), unit: unit.into(), ..Default::default() };
    let start = v.fmt.data_start;
    let pieces = v.pieces(start..v.n_rows().max(start));
    let orig = || pieces.iter().filter(|p| !p.1.new);
    col.first = orig().map(|p| p.1.start).min().unwrap_or(0);
    let end = orig().map(|p| p.1.start + p.1.len).max().unwrap_or(0);
    col.vals = vec![f64::NAN; (end - col.first) as usize];
    for (log, p) in &pieces {
        let a = ((log - start) as usize).min(vals.len());
        let b = ((log - start + p.len) as usize).min(vals.len());
        let s = &vals[a..b];
        if p.new {
            col.new_vals.extend(s.iter().enumerate().map(|(i, &x)| ((p.start + i as u64) as u32, x)));
        } else {
            let o = (p.start - col.first) as usize;
            col.vals[o..o + s.len()].copy_from_slice(s);
        }
    }
    col
}

pub enum Outcome {
    Col(Arc<VirtCol>),
    Text(String),
}

/// Ziel, Ergebnis und gegebenenfalls Fehlermeldung
pub type Results = Vec<(Target, Outcome, Option<String>)>;

/// Einmalige Berechnung einer ganzen Spalte. `None` bei Abbruch.
pub fn column_values(v: &View, text: &str, p: &Progress) -> Option<Result<Vec<f64>, String>> {
    let e = match parse(text.trim().trim_start_matches('='), &Names::new(v)) {
        Ok(e) => e,
        Err(e) => return Some(Err(e)),
    };
    let mut cols = HashMap::new();
    load(v, [&e], &mut cols, p)?;
    Some(Ctx { v, cols: &cols }.eval(&e).map(|r| spread(v, r)))
}

fn spread(v: &View, r: Val) -> Vec<f64> {
    let n = v.n_data_rows() as usize;
    match r {
        Val::S(x) => vec![x; n],
        Val::V(x) => {
            let mut x = Arc::unwrap_or_clone(x);
            x.resize(n, f64::NAN);
            x
        }
    }
}

fn load<'a>(v: &View, exprs: impl IntoIterator<Item = &'a Expr>, cols: &mut HashMap<usize, Arc<Vec<f64>>>, p: &Progress) -> Option<()> {
    let mut need = vec![];
    for e in exprs {
        e.walk(&mut |e| {
            if let Expr::Col(c) = e
                && !cols.contains_key(c) && !need.contains(c)
            {
                need.push(*c);
            }
        });
    }
    if !need.is_empty() {
        for (c, x) in need.iter().zip(v.extract(&need, p)?) {
            cols.insert(*c, Arc::new(x));
        }
    }
    Some(())
}

/// Rechnet alle Formeln in der Reihenfolge ihrer Abhängigkeiten. `None` bei Abbruch.
pub fn run(mut v: View, p: &Progress) -> Option<Results> {
    let calcs = v.calcs.clone();
    let names = Names::new(&v);
    let start = v.fmt.data_start;
    // Position jedes Ziels; gelöschte Ziele ruhen.
    let mut cell_at: HashMap<usize, BTreeMap<u64, usize>> = HashMap::new();
    let mut col_at: HashMap<usize, usize> = HashMap::new();
    let mut place = vec![None; calcs.len()];
    for (i, c) in calcs.iter().enumerate() {
        match c.target {
            Target::Col(k) => {
                if let Some(c) = names.pos(ColSrc::Virt(k)) {
                    place[i] = Some((None, c));
                    col_at.insert(c, i);
                }
            }
            Target::Cell(r, c) => {
                if let Some((r, c)) = logical(&v, r).and_then(|r| Some((r, names.col(&v, r, c)?))) {
                    place[i] = Some((Some(r), c));
                    cell_at.entry(c).or_default().insert(r, i);
                }
            }
        }
    }
    let exprs: Vec<Result<Expr, String>> = calcs.iter().map(|c| parse(&render(&v, &names, &c.toks), &names)).collect();

    let mut users: Vec<Vec<usize>> = vec![vec![]; calcs.len()];
    let mut open = vec![0usize; calcs.len()];
    for (i, e) in exprs.iter().enumerate() {
        let Ok(e) = e else { continue };
        let mut dep = |rows: Range<u64>, c: usize| {
            let col = col_at.get(&c).filter(|_| rows.end > start);
            for &d in cell_at.get(&c).into_iter().flat_map(|m| m.range(rows.clone())).map(|x| x.1).chain(col) {
                users[d].push(i);
                open[i] += 1;
            }
        };
        e.walk(&mut |e| match e {
            Expr::Col(c) => dep(start..u64::MAX, *c),
            Expr::Cells(r, c, _) => c.clone().for_each(|c| dep(r.clone(), c)),
            _ => {}
        });
    }
    let mut queue: Vec<usize> = (0..calcs.len()).filter(|&i| open[i] == 0).collect();
    let mut cols = HashMap::new();
    // Alle sofort lesbaren Spalten in einem einzigen Durchlauf holen.
    let simple = |i: usize| exprs[i].as_ref().ok().filter(|_| place[i].is_some()).and_then(plain);
    let first = queue.iter().filter(|&&i| place[i].is_some() && simple(i).is_none());
    load(&v, first.filter_map(|&i| exprs[i].as_ref().ok()), &mut cols, p)?;
    let mut ready: HashMap<usize, f64> = HashMap::new();

    let mut out = vec![];
    let mut done = vec![false; calcs.len()];
    for k in 0..calcs.len() {
        if p.cancelled() {
            return None;
        }
        // Was übrig bleibt, hängt im Kreis voneinander ab.
        let ring = k >= queue.len();
        if ring {
            queue.push(done.iter().position(|d| !d).unwrap());
        }
        let i = queue[k];
        done[i] = true;
        if !ring {
            for &u in &users[i] {
                open[u] -= 1;
                if open[u] == 0 && !done[u] {
                    queue.push(u);
                }
            }
        }
        let Some((row, col)) = place[i] else { continue };
        if !ring && simple(i).is_some() && !ready.contains_key(&i) {
            // Alle Kennwerte, die jetzt schon feststehen, teilen sich die Durchläufe.
            let list: Vec<_> = queue[k..].iter().filter_map(|&i| simple(i).map(|(f, c)| (i, f, c))).collect();
            aggregates(&v, &list, &mut ready, p)?;
        }
        let val = match &exprs[i] {
            Ok(_) if !ring && ready.contains_key(&i) => Ok(Val::S(ready[&i])),
            _ if ring => Err("Zirkelbezug: Die Formel hängt von sich selbst ab".to_owned()),
            Err(e) => Err(e.clone()),
            Ok(e) => {
                load(&v, [e], &mut cols, p)?;
                Ctx { v: &v, cols: &cols }.eval(e)
            }
        };
        let (outcome, err) = match calcs[i].target {
            Target::Col(c) => {
                let (vals, err) = match val {
                    Ok(x) => (spread(&v, x), None),
                    Err(e) => (vec![], Some(e)),
                };
                let old = v.virt[c as usize].clone();
                let new = Arc::new(virt_col(&v, &old.name, &old.unit, &vals));
                Arc::make_mut(&mut v.virt)[c as usize] = new.clone();
                (Outcome::Col(new), err)
            }
            Target::Cell(r, c) => {
                // Eine ganze Spalte in einer Zelle meint den Wert derselben Zeile.
                let at = row.and_then(|r| r.checked_sub(start)).map(|r| r as usize);
                let val = val.and_then(|x| match (x, at) {
                    (Val::S(x), _) => Ok(x),
                    (Val::V(x), Some(at)) if x.len() as u64 == v.n_data_rows() => Ok(x[at]),
                    _ => Err("Das Ergebnis ist eine ganze Spalte. Nimm z. B. MITTELWERT([Spalte]).".into()),
                });
                let (text, err) = match val {
                    Ok(x) if x.is_finite() => (v.format_value(x), None),
                    Ok(_) => ("#WERT!".into(), Some("Das Ergebnis ist keine gültige Zahl".into())),
                    Err(e) => ("#FEHLER!".into(), Some(e)),
                };
                v.put_edit(r, c, text.clone());
                (Outcome::Text(text), err)
            }
        };
        if row.is_none_or(|r| r >= start) {
            cols.remove(&col);
        }
        out.push((calcs[i].target, outcome, err));
    }
    Some(out)
}

/// Zahl aus einer einzelnen Zelle, in Metadatenzeilen unabhängig vom Spaltentyp.
pub fn loose_value(text: &[u8], dec: u8) -> f64 {
    parse_num(text, dec).or_else(|| parse_time(text)).unwrap_or(f64::NAN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zellbereiche() {
        assert_eq!(parse_range("A22:Z500"), Some((0..26, Some(22), Some(500))));
        assert_eq!(parse_range("am bis v"), Some((21..39, None, None)));
        assert_eq!(parse_range("B3 - AA"), Some((1..27, Some(3), None)));
        assert_eq!(parse_range("$C$5"), Some((2..3, Some(5), Some(5))));
        for t in ["", "12", "A0", "A:", "A1x", "Kraft"] {
            assert_eq!(parse_range(t), None, "{t}");
        }
    }
}
