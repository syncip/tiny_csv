//! Schnelle Zerlegung von CSV-Zeilen sowie Parser für Zahlen und Zeitstempel.

use super::detect::Kind;
use memchr::{memchr, memchr_iter};

/// Entfernt Leerraum und ein umschließendes Anführungszeichen-Paar.
#[inline]
pub fn trim_field(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t' | b'\r', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t' | b'\r'] = s {
        s = rest;
    }
    if s.len() >= 2 && s[0] == b'"' && s[s.len() - 1] == b'"' {
        return trim_field(&s[1..s.len() - 1]);
    }
    s
}

const POW10: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

/// Parst eine Zahl. `dec` ist der Dezimaltrenner (`.` oder `,`).
/// `nan` ergibt `Some(NaN)`, Text und leere Felder ergeben `None`.
#[inline]
pub fn parse_num(field: &[u8], dec: u8) -> Option<f64> {
    let s = trim_field(field);
    if s.is_empty() {
        return None;
    }
    let (neg, mut i) = match s[0] {
        b'-' => (true, 1),
        b'+' => (false, 1),
        _ => (false, 0),
    };
    let mut mant: u64 = 0;
    let mut digits = 0usize;
    let mut scale: i32 = 0;
    while i < s.len() && s[i].is_ascii_digit() {
        mant = mant.wrapping_mul(10).wrapping_add((s[i] - b'0') as u64);
        digits += 1;
        i += 1;
    }
    if i < s.len() && s[i] == dec {
        i += 1;
        while i < s.len() && s[i].is_ascii_digit() {
            mant = mant.wrapping_mul(10).wrapping_add((s[i] - b'0') as u64);
            digits += 1;
            scale -= 1;
            i += 1;
        }
    }
    if digits == 0 {
        return parse_special(s);
    }
    if i < s.len() && (s[i] == b'e' || s[i] == b'E') {
        let mut j = i + 1;
        let eneg = match s.get(j) {
            Some(b'-') => {
                j += 1;
                true
            }
            Some(b'+') => {
                j += 1;
                false
            }
            _ => false,
        };
        let start = j;
        let mut e: i32 = 0;
        while j < s.len() && s[j].is_ascii_digit() {
            e = (e * 10 + (s[j] - b'0') as i32).min(9999);
            j += 1;
        }
        if j > start {
            scale += if eneg { -e } else { e };
            i = j;
        }
    }
    if i != s.len() {
        return parse_grouped(s, dec);
    }
    // Exakt, solange Mantisse < 2^53 und |Exponent| <= 22 (Clinger).
    if digits <= 19 && mant < (1 << 53) && (-22..=22).contains(&scale) {
        let m = mant as f64;
        let v = if scale < 0 { m / POW10[(-scale) as usize] } else { m * POW10[scale as usize] };
        return Some(if neg { -v } else { v });
    }
    parse_slow(s, dec)
}

#[cold]
fn parse_special(s: &[u8]) -> Option<f64> {
    if s.eq_ignore_ascii_case(b"nan") {
        return Some(f64::NAN);
    }
    None
}

#[cold]
fn parse_slow(s: &[u8], dec: u8) -> Option<f64> {
    let buf: Vec<u8> = s.iter().map(|&b| if b == dec { b'.' } else { b }).collect();
    fast_float2::parse::<f64, _>(&buf[..]).ok()
}

/// Zahlen mit Tausendertrennern wie `1.234.567,89` oder `1,234.5`.
#[cold]
fn parse_grouped(s: &[u8], dec: u8) -> Option<f64> {
    let group = if dec == b',' { b'.' } else { b',' };
    let body = match s[0] {
        b'-' | b'+' => &s[1..],
        _ => s,
    };
    let int_len = memchr(dec, body).unwrap_or(body.len());
    let (int, frac) = body.split_at(int_len);
    if memchr(group, int).is_none() || memchr(group, frac).is_some() {
        return None;
    }
    for (k, part) in int.split(|&b| b == group).enumerate() {
        let len_ok = if k == 0 { (1..=3).contains(&part.len()) } else { part.len() == 3 };
        if !len_ok || !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
    }
    let buf: Vec<u8> = s.iter().copied().filter(|&b| b != group).collect();
    parse_slow(&buf, dec)
}

fn take_num(s: &mut &[u8], min: usize, max: usize) -> Option<i64> {
    let n = s.iter().take(max).take_while(|b| b.is_ascii_digit()).count();
    if n < min {
        return None;
    }
    let v = s[..n].iter().fold(0i64, |a, b| a * 10 + (b - b'0') as i64);
    *s = &s[n..];
    Some(v)
}

fn take(s: &mut &[u8], set: &[u8]) -> Option<u8> {
    let c = *s.first()?;
    if set.contains(&c) {
        *s = &s[1..];
        Some(c)
    } else {
        None
    }
}

/// Tage seit 1970-01-01 (gregorianisch, nach Howard Hinnant).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, doy - (153 * mp + 2) / 5 + 1)
}

fn parse_clock(s: &mut &[u8]) -> Option<f64> {
    let h = take_num(s, 1, 2)?;
    take(s, b":")?;
    let m = take_num(s, 2, 2)?;
    let mut sec = 0.0;
    if take(s, b":").is_some() {
        let sc = take_num(s, 2, 2)?;
        sec = sc as f64;
        if take(s, b".,:").is_some() {
            let n = s.iter().take_while(|b| b.is_ascii_digit()).count();
            if n == 0 {
                return None;
            }
            let mut frac = 0.0;
            for (k, b) in s[..n].iter().enumerate().take(15) {
                frac += (b - b'0') as f64 / POW10[k + 1];
            }
            sec += frac;
            *s = &s[n..];
        }
    }
    if h > 24 || m > 59 || sec >= 61.0 {
        return None;
    }
    Some(h as f64 * 3600.0 + m as f64 * 60.0 + sec)
}

/// Parst `2026-01-31 12:34:56.789`, ISO 8601 mit Zeitzone, `31.01.2026 12:34:56,789`,
/// `31/01/2026` und reine Uhrzeiten. Ergebnis: Sekunden seit 1970 bzw. seit Mitternacht.
pub fn parse_time(field: &[u8]) -> Option<f64> {
    let full = trim_field(field);
    if full.len() < 4 || !full[0].is_ascii_digit() {
        return None;
    }
    let mut s = full;
    if let Some(t) = parse_clock(&mut s) {
        return s.is_empty().then_some(t);
    }
    let mut s = full;
    let a = take_num(&mut s, 1, 4)?;
    let sep = take(&mut s, b"-./_")?;
    let b = take_num(&mut s, 1, 2)?;
    take(&mut s, &[sep])?;
    let c = take_num(&mut s, 2, 4)?;
    let (y, m, d) = if a > 31 { (a, b, c) } else { (if c < 100 { 2000 + c } else { c }, b, a) };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let mut t = days_from_civil(y, m, d) as f64 * 86400.0;
    if s.is_empty() {
        return Some(t);
    }
    take(&mut s, b" T_")?;
    while take(&mut s, b" ").is_some() {}
    t += parse_clock(&mut s)?;
    while take(&mut s, b" ").is_some() {}
    match take(&mut s, b"Z+-") {
        Some(sign @ (b'+' | b'-')) => {
            let h = take_num(&mut s, 2, 2)?;
            take(&mut s, b":");
            let m = take_num(&mut s, 2, 2).unwrap_or(0);
            let off = (h * 3600 + m * 60) as f64;
            t += if sign == b'+' { -off } else { off };
        }
        Some(_) => {}
        None => {}
    }
    s.is_empty().then_some(t)
}

/// Unterscheidet bei gültigen Zeitangaben zwischen Datum, Uhrzeit und beidem.
pub fn time_kind(field: &[u8]) -> Option<Kind> {
    parse_time(field)?;
    let f = trim_field(field);
    Some(match (f.iter().position(|&b| b == b':'), f.iter().take_while(|b| b.is_ascii_digit()).count()) {
        (None, _) => Kind::Date,
        (Some(p), n) if p == n => Kind::Clock,
        _ => Kind::Time,
    })
}

/// Wert einer Spalte mit festgelegtem Typ. Zusätzlich zu `parse_time` gelten hier kompakte Formen:
/// `20261231`, `080509` (HHMMSS), Excel-Tageszahlen und Unix-Zeit in s, ms oder µs.
pub fn parse_as(field: &[u8], kind: Kind, dec: u8) -> Option<f64> {
    if !kind.is_time() {
        return parse_num(field, dec);
    }
    if let Some(t) = parse_time(field) {
        return Some(match kind {
            Kind::Date => (t / 86400.0).floor() * 86400.0,
            Kind::Clock if t >= 86401.0 => t.rem_euclid(86400.0),
            _ => t,
        });
    }
    let v = parse_num(field, dec).or_else(|| parse_num(field, b'.')).filter(|v| *v >= 0.0)?;
    let ymd = |v: f64| {
        let v = v as i64;
        let ok = |y: i64, m: i64, d: i64| (1900..2200).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d);
        let (a, b) = ((v / 10000, v / 100 % 100, v % 100), (v % 10000, v / 10000 % 100, v / 1_000_000));
        [a, b].into_iter().find(|t| ok(t.0, t.1, t.2)).map(|(y, m, d)| days_from_civil(y, m, d) as f64 * 86400.0)
    };
    let hms = |v: f64| {
        let i = v as i64;
        let (h, m, s) = (i / 10000, i / 100 % 100, i % 100);
        (h < 24 && m < 60 && s < 60).then(|| (h * 3600 + m * 60 + s) as f64 + v.fract())
    };
    let excel = |v: f64| (20_000.0..80_000.0).contains(&v).then(|| ((v - 25569.0) * 86_400_000.0).round() / 1000.0);
    match kind {
        Kind::Clock if v < 1.0 && v > 0.0 => Some((v * 86_400_000.0).round() / 1000.0),
        Kind::Clock => hms(v),
        Kind::Date => ymd(v).or_else(|| excel(v.floor())),
        _ => excel(v).or_else(|| match v {
            v if (1.9e13..2.2e13).contains(&v) => Some(ymd((v / 1e6).floor())? + hms(v % 1e6)?),
            v if v > 1e14 => Some(v / 1e6),
            v if v > 1e11 => Some(v / 1e3),
            v if v > 1e8 => Some(v),
            _ => None,
        }),
    }
}

/// Ruft `f(index, feld)` für jedes Feld auf; bei `false` wird abgebrochen.
#[inline]
pub fn for_fields(line: &[u8], delim: u8, mut f: impl FnMut(usize, &[u8]) -> bool) {
    let mut start = 0;
    let mut idx = 0;
    if memchr(b'"', line).is_none() {
        for p in memchr_iter(delim, line) {
            if !f(idx, &line[start..p]) {
                return;
            }
            idx += 1;
            start = p + 1;
        }
        f(idx, &line[start..]);
        return;
    }
    loop {
        let end = field_end(line, start, delim);
        if !f(idx, &line[start..end]) || end >= line.len() {
            return;
        }
        idx += 1;
        start = end + 1;
    }
}

/// Ende des Felds ab `start`; Anführungszeichen gelten nur am Feldanfang.
pub fn field_end(line: &[u8], start: usize, delim: u8) -> usize {
    let mut i = start;
    if line.get(i) == Some(&b'"') {
        i += 1;
        while let Some(p) = memchr(b'"', &line[i..]) {
            i += p + 1;
            if line.get(i) == Some(&b'"') {
                i += 1;
            } else {
                return memchr(delim, &line[i..]).map_or(line.len(), |p| i + p);
            }
        }
        // Nicht geschlossen: wie gewöhnlichen Text behandeln.
        i = start;
    }
    memchr(delim, &line[i..]).map_or(line.len(), |p| i + p)
}

/// Feldgrenzen einer Zeile: `out[k]..out[k + 1] - 1` ist Feld `k`.
pub fn split_offsets(line: &[u8], delim: u8) -> Vec<u32> {
    let mut v = vec![0u32];
    let mut pos = 0u32;
    for_fields(line, delim, |_, f| {
        pos += f.len() as u32 + 1;
        v.push(pos);
        true
    });
    v
}

/// Liefert das n-te Feld. Überspringt Felder blockweise, damit breite Zeilen schnell bleiben.
#[inline]
pub fn nth_field(line: &[u8], delim: u8, n: usize) -> Option<&[u8]> {
    if memchr(b'"', line).is_some() {
        let mut res = None;
        for_fields(line, delim, |i, f| {
            if i == n {
                // SAFETY-frei: Bereich über Zeigerabstand bestimmen
                let off = f.as_ptr() as usize - line.as_ptr() as usize;
                res = Some((off, off + f.len()));
                return false;
            }
            true
        });
        return res.map(|(a, b)| &line[a..b]);
    }
    let mut pos = 0;
    let mut left = n;
    while left > 0 && pos + 64 <= line.len() {
        let c = line[pos..pos + 64].iter().map(|&b| (b == delim) as u8).sum::<u8>() as usize;
        if c >= left {
            break;
        }
        left -= c;
        pos += 64;
    }
    while left > 0 {
        pos += memchr(delim, &line[pos..])? + 1;
        left -= 1;
    }
    let end = memchr(delim, &line[pos..]).map_or(line.len(), |p| pos + p);
    Some(&line[pos..end])
}

/// Parst eine ganze Zeile numerisch nach `out`; fehlende und ungültige Werte werden `NaN`.
/// `first` ist das erste Feld, das nach `out[0]` geschrieben wird.
pub fn parse_row_f32(line: &[u8], delim: u8, dec: u8, first: usize, out: &mut [f32]) {
    parse_row(line, delim, dec, first, out, f32::NAN, 18, |v| v as f32)
}

/// Wie `parse_row_f32` in voller Genauigkeit
pub fn parse_row_f64(line: &[u8], delim: u8, dec: u8, first: usize, out: &mut [f64]) {
    parse_row(line, delim, dec, first, out, f64::NAN, 15, |v| v)
}

/// Bis `digits` Ziffern gilt der schnelle Weg als genau genug.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn parse_row<T: Copy>(line: &[u8], delim: u8, dec: u8, first: usize, out: &mut [T], nan: T, digits: usize, to: impl Fn(f64) -> T) {
    let mut filled = 0;
    let begin = if first == 0 {
        Some(line)
    } else if memchr(b'"', line).is_none() {
        nth_field(line, delim, first)
            .map(|f| &line[f.as_ptr() as usize - line.as_ptr() as usize..])
    } else {
        for_fields(line, delim, |i, f| {
            if i >= first && i - first < out.len() {
                out[i - first] = parse_num(f, dec).map_or(nan, &to);
                filled = i - first + 1;
            }
            i + 1 < first + out.len()
        });
        None
    };
    if let Some(mut s) = begin {
        while filled < out.len() {
            let (v, used) = parse_prefix(s, delim, dec, digits);
            out[filled] = to(v);
            filled += 1;
            if used >= s.len() {
                break;
            }
            s = &s[used + 1..];
        }
    }
    out[filled..].fill(nan);
}

/// Zahl am Anfang von `s` bis zum Trennzeichen. Rückgabe: Wert und Position des Trenners.
#[inline(always)]
fn parse_prefix(s: &[u8], delim: u8, dec: u8, most: usize) -> (f64, usize) {
    let mut i = 0;
    let neg = s.first() == Some(&b'-');
    if neg {
        i = 1;
    }
    let mut mant: u64 = 0;
    let mut digits = 0;
    let mut frac = 0usize;
    while let Some(d) = s.get(i).map(|b| b.wrapping_sub(b'0')).filter(|&d| d < 10) {
        mant = mant.wrapping_mul(10).wrapping_add(d as u64);
        digits += 1;
        i += 1;
    }
    if dec != delim && s.get(i) == Some(&dec) {
        i += 1;
        while let Some(d) = s.get(i).map(|b| b.wrapping_sub(b'0')).filter(|&d| d < 10) {
            mant = mant.wrapping_mul(10).wrapping_add(d as u64);
            frac += 1;
            i += 1;
        }
        digits += frac;
    }
    let at_end = i >= s.len() || s[i] == delim;
    if at_end && digits > 0 && digits <= most {
        let v = mant as f64 / POW10[frac.min(22)];
        return (if neg { -v } else { v }, i);
    }
    let end = field_end(s, 0, delim);
    (parse_num(&s[..end], dec).unwrap_or(f64::NAN), end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zahlen() {
        assert_eq!(parse_num(b"1.5", b'.'), Some(1.5));
        assert_eq!(parse_num(b" -0,125 ", b','), Some(-0.125));
        assert_eq!(parse_num(b"\"3,5\"", b','), Some(3.5));
        assert_eq!(parse_num(b"1,2E-3", b','), Some(0.0012));
        assert_eq!(parse_num(b"1.234.567,5", b','), Some(1234567.5));
        assert_eq!(parse_num(b"1.5", b','), None);
        assert_eq!(parse_num(b"12 mm", b'.'), None);
        assert_eq!(parse_num(b"", b'.'), None);
        assert_eq!(parse_num(b"-", b'.'), None);
        assert_eq!(parse_num(b"01.02.2026", b'.'), None);
        assert!(parse_num(b"NaN", b'.').unwrap().is_nan());
        for s in ["0.1", "123456.789012", "1e300", "2.2250738585072014e-308", "9007199254740993"] {
            assert_eq!(parse_num(s.as_bytes(), b'.'), Some(s.parse().unwrap()), "{s}");
        }
    }

    #[test]
    fn zeiten() {
        let iso = parse_time(b"2026-01-31 12:34:56.5").unwrap();
        assert_eq!(parse_time(b"31.01.2026 12:34:56,5"), Some(iso));
        assert_eq!(parse_time(b"2026-01-31T12:34:56.5Z"), Some(iso));
        assert_eq!(parse_time(b"2026-01-31T13:34:56.5+01:00"), Some(iso));
        assert_eq!(parse_time(b"1970-01-02"), Some(86400.0));
        assert_eq!(parse_time(b"01:00:01"), Some(3601.0));
        assert_eq!(parse_time(b"1.5"), None);
        assert_eq!(parse_time(b"2026-13-01"), None);
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
    }

    #[test]
    fn felder() {
        let get = |l: &str, n| nth_field(l.as_bytes(), b';', n).map(|f| String::from_utf8_lossy(f).into_owned());
        assert_eq!(get("a;b;c", 1).as_deref(), Some("b"));
        assert_eq!(get("a;\"b;x\";c", 2).as_deref(), Some("c"));
        assert_eq!(get("a;5\" Rohr;c", 2).as_deref(), Some("c"));
        assert_eq!(get("a;b", 5), None);
        let wide = (0..500).map(|i| i.to_string()).collect::<Vec<_>>().join(";");
        for n in [0, 1, 63, 64, 200, 499] {
            assert_eq!(get(&wide, n), Some(n.to_string()));
        }
        let mut out = vec![0.0; 6];
        parse_row_f32(b"9;1,5;;-2;x;1e2", b';', b',', 1, &mut out);
        assert_eq!(out[0], 1.5);
        assert!(out[1].is_nan() && out[3].is_nan() && out[5].is_nan());
        assert_eq!((out[2], out[4]), (-2.0, 100.0));
    }
}
