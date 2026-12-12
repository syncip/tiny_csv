//! Frei definierbare Datums- und Zeitformate wie `TT.MM.JJJJ hh:mm:ss.fff`.
//!
//! `J`/`Y` Jahr, `M` Monat (`MMM` als Name), `T`/`D` Tag, `h` Stunde, `m` Minute, `s` Sekunde,
//! `f` Sekundenbruchteil, `AP` für AM/PM, `?` ein beliebiges Zeichen, `*` beliebig viele.
//! Text in einfachen Anführungszeichen sowie alle übrigen Zeichen stehen für sich selbst.

use super::detect::Kind;
use super::parse::{days_from_civil, trim_field};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    Year(usize),
    Month(usize),
    MonthName,
    Day(usize),
    Hour(usize),
    Minute(usize),
    Second(usize),
    Fraction,
    AmPm,
    Any,
    Rest,
    Lit(char),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Pattern {
    pub text: String,
    parts: Vec<Part>,
    pub kind: Kind,
}

const MONTHS: [&[&str]; 12] = [
    &["jan", "jän"],
    &["feb"],
    &["mar", "mär", "mrz"],
    &["apr"],
    &["may", "mai"],
    &["jun"],
    &["jul"],
    &["aug"],
    &["sep"],
    &["oct", "okt"],
    &["nov"],
    &["dec", "dez"],
];

impl Pattern {
    pub fn new(text: &str) -> Result<Self, String> {
        let c: Vec<char> = text.trim().chars().collect();
        let mut parts = vec![];
        let mut i = 0;
        while i < c.len() {
            let n = c[i..].iter().take_while(|x| **x == c[i]).count();
            let (part, used) = match c[i] {
                'J' | 'j' | 'Y' | 'y' if n == 2 || n == 4 => (Part::Year(n), n),
                'M' if n == 3 || n == 4 => (Part::MonthName, n),
                'M' if n <= 2 => (Part::Month(n), n),
                // Ein einzelnes T trennt in ISO-Angaben Datum und Uhrzeit: `TTThh` = Tag, „T“, Stunde.
                'T' | 'D' | 'd' if n >= 2 => (Part::Day(2), 2),
                'h' | 'H' if n <= 2 => (Part::Hour(n), n),
                'm' if n <= 2 => (Part::Minute(n), n),
                's' | 'S' if n <= 2 => (Part::Second(n), n),
                'f' | 'F' => (Part::Fraction, n),
                'A' if matches!(c.get(i + 1), Some('P' | 'M')) => (Part::AmPm, 2),
                '?' => (Part::Any, 1),
                '*' => (Part::Rest, n),
                '\'' => {
                    let end = c[i + 1..].iter().position(|x| *x == '\'').ok_or("Schließendes ' fehlt.")?;
                    parts.extend(c[i + 1..i + 1 + end].iter().map(|x| Part::Lit(*x)));
                    i += end + 2;
                    continue;
                }
                'J' | 'j' | 'Y' | 'y' => return Err("Jahr bitte als JJJJ oder JJ schreiben.".into()),
                x => (Part::Lit(x), 1),
            };
            parts.push(part);
            i += used;
        }
        let has = |f: fn(&Part) -> bool| parts.iter().any(f);
        let day = has(|p| matches!(p, Part::Day(_)));
        let month = has(|p| matches!(p, Part::Month(_) | Part::MonthName));
        let year = has(|p| matches!(p, Part::Year(_)));
        let clock = has(|p| matches!(p, Part::Hour(_) | Part::Minute(_) | Part::Second(_)));
        let kind = match (day && month && year, day || month || year, clock) {
            (true, _, true) => Kind::Time,
            (true, _, false) => Kind::Date,
            (false, false, true) => Kind::Clock,
            (false, true, _) => return Err("Ein Datum braucht Tag, Monat und Jahr.".into()),
            _ => return Err("Das Format enthält weder Datum noch Uhrzeit.".into()),
        };
        Ok(Self { text: text.trim().to_owned(), parts, kind })
    }

    /// Sekunden seit 1970 bzw. seit Mitternacht.
    pub fn parse(&self, field: &[u8]) -> Option<f64> {
        let text = std::str::from_utf8(trim_field(field)).ok()?;
        let (mut y, mut mo, mut d, mut h, mut mi, mut s, mut frac, mut pm) = (1970, 1, 1, 0, 0, 0, 0.0, None);
        let mut t = text;
        for (i, p) in self.parts.iter().enumerate() {
            // Folgt direkt eine weitere Zahl, gilt die genaue Stellenzahl, sonst sind führende Nullen freiwillig.
            let tight = matches!(
                self.parts.get(i + 1),
                Some(Part::Year(_) | Part::Month(_) | Part::Day(_) | Part::Hour(_) | Part::Minute(_) | Part::Second(_) | Part::Fraction)
            );
            let mut num = |width: usize, max: usize| -> Option<i64> {
                let n = t.bytes().take(if tight { width } else { max }).take_while(u8::is_ascii_digit).count();
                if n == 0 || (tight && n < width) {
                    return None;
                }
                let v = t[..n].parse().ok();
                t = &t[n..];
                v
            };
            match *p {
                Part::Year(n) => {
                    y = num(n, n)?;
                    if n == 2 {
                        y += if y < 70 { 2000 } else { 1900 };
                    }
                }
                Part::Month(n) => mo = num(n, 2)?,
                Part::Day(n) => d = num(n, 2)?,
                Part::Hour(n) => h = num(n, 2)?,
                Part::Minute(n) => mi = num(n, 2)?,
                Part::Second(n) => s = num(n, 2)?,
                Part::Fraction => {
                    let n = t.bytes().take_while(u8::is_ascii_digit).count();
                    if n > 0 {
                        frac = t[..n].parse::<f64>().ok()? / 10f64.powi(n as i32);
                    }
                    t = &t[n..];
                }
                Part::MonthName => {
                    let low: String = t.chars().take(3).flat_map(char::to_lowercase).collect();
                    mo = MONTHS.iter().position(|m| m.contains(&low.as_str()))? as i64 + 1;
                    t = t.trim_start_matches(char::is_alphabetic);
                    t = t.strip_prefix('.').unwrap_or(t);
                }
                Part::AmPm => {
                    let low: String = t.chars().take(2).flat_map(char::to_lowercase).collect();
                    pm = Some(match low.as_str() {
                        "am" => false,
                        "pm" => true,
                        _ => return None,
                    });
                    t = &t[2..];
                }
                Part::Any => t = &t[t.chars().next()?.len_utf8()..],
                Part::Rest => match self.parts.get(i + 1) {
                    Some(Part::Lit(c)) => t = &t[t.find(*c)?..],
                    Some(_) => t = t.trim_start_matches(|c: char| !c.is_ascii_digit()),
                    None => t = "",
                },
                Part::Lit(' ') => t = t.strip_prefix(' ')?.trim_start(),
                // Dezimalpunkt und -komma vor Sekundenbruchteilen sind gleichwertig.
                Part::Lit('.' | ',') if matches!(self.parts.get(i + 1), Some(Part::Fraction)) => {
                    match t.strip_prefix(['.', ',']) {
                        Some(r) => t = r,
                        None if t.is_empty() => {}
                        None => return None,
                    }
                }
                Part::Lit(c) => t = t.strip_prefix(c)?,
            }
        }
        match pm {
            Some(true) if h < 12 => h += 12,
            Some(false) if h == 12 => h = 0,
            _ => {}
        }
        if !t.is_empty() || !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 24 || mi > 59 || s > 60 {
            return None;
        }
        let clock = (h * 3600 + mi * 60 + s) as f64 + frac;
        Some(if self.kind == Kind::Clock { clock } else { days_from_civil(y, mo, d) as f64 * 86400.0 + clock })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eigene_formate() {
        let t = |p: &str, s: &str| Pattern::new(p).unwrap().parse(s.as_bytes());
        let day = days_from_civil(2026, 8, 17) as f64 * 86400.0;
        let at = |h: f64, m: f64, s: f64| h * 3600.0 + m * 60.0 + s;
        for (p, s, v) in [
            ("TT.MM.JJJJ", "17.08.2026", day),
            ("TT.MM.JJJJ", "17.8.2026", day),
            ("JJJJ_MM_TT", "2026_08_17", day),
            ("TTMMJJ", "170826", day),
            ("MM/DD/YYYY", "08/17/2026", day),
            ("TT-MMM-JJJJ", "17-Aug-2026", day),
            ("TT. MMMM JJJJ", "17. August 2026", day),
            ("TTMMJJJJ_hhmmss", "17082026_085550", day + at(8.0, 55.0, 50.0)),
            ("JJJJ-MM-TTThh:mm:ss.fffZ", "2026-08-17T08:55:50.826Z", day + at(8.0, 55.0, 50.826)),
            ("'Tag' JJJJMMTT*hh_mm", "Tag 20260817 um 08_55", day + at(8.0, 55.0, 0.0)),
            ("hh:mm:ss:fff", "08:55:50:826", at(8.0, 55.0, 50.826)),
            ("hh:mm:ss.fff", "08:55:50,5", at(8.0, 55.0, 50.5)),
            ("h:mm AP", "1:05 PM", at(13.0, 5.0, 0.0)),
            ("hhmmssfff", "085550826", at(8.0, 55.0, 50.826)),
        ] {
            assert!((t(p, s).unwrap_or(f64::NAN) - v).abs() < 1e-6, "{p} / {s}: {:?}", t(p, s));
        }
        assert_eq!(t("TT.MM.JJJJ", "Werkzeug_ID"), None);
        assert_eq!(t("TT.MM.JJJJ", "17.13.2026"), None);
        assert_eq!(t("hh:mm", "08:55:50"), None);
        assert!(Pattern::new("MM.JJJJ").is_err() && Pattern::new("abc").is_err() && Pattern::new("").is_err());
        assert_eq!(Pattern::new("JJJJMMTT hh").unwrap().kind, Kind::Time);
    }
}
