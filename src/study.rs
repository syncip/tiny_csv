//! Auswertungen über ganze Messreihen: Datenprüfung, Mittelkurve aus Wiederholungen und Kennlinie eines Sensors.

use crate::stats::{Model, Regression, median, regression};
use std::collections::HashSet;

// ---- Datenprüfung ------------------------------------------------------------------------

/// Befund zu einer Spalte
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub n: usize,
    /// Leere oder nicht lesbare Werte
    pub missing: usize,
    /// Davon am Ende der Spalte
    pub tail: usize,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub std: f64,
    /// Längste Folge gleicher Werte: erste Stelle und Länge
    pub stuck: (usize, usize),
    /// Längste Folge am größten oder kleinsten Wert, falls das nach Übersteuerung aussieht
    pub clipped: Option<(usize, usize)>,
}

impl Check {
    /// Was daran auffällt, in Worten. Leer heißt unauffällig.
    pub fn notes(&self) -> Vec<String> {
        let have = self.n - self.missing;
        if have == 0 {
            return vec!["enthält keine Zahlen".into()];
        }
        let mut out = vec![];
        if self.missing > 0 {
            out.push(format!("{} {}", count(self.missing), if self.missing == 1 { "fehlender Wert" } else { "fehlende Werte" }));
        }
        if self.min == self.max {
            if have > 1 {
                out.push("überall gleich".into());
            }
            return out;
        }
        if let Some((at, n)) = self.clipped {
            out.push(format!("{} gleiche Werte am Anschlag ab Wert {}, vielleicht übersteuert", count(n), count(at + 1)));
        } else if self.stuck.1 >= 50 && self.stuck.1 * 100 >= have {
            out.push(format!("{} gleiche Werte ab Wert {}, Sensor könnte hängen", count(self.stuck.1), count(self.stuck.0 + 1)));
        }
        out
    }
}

/// Zahl mit Tausenderpunkten
fn count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    out
}

pub fn check(y: &[f64]) -> Check {
    let mut c = Check {
        n: y.len(),
        missing: 0,
        tail: y.iter().rev().take_while(|v| !v.is_finite()).count(),
        min: f64::INFINITY,
        max: f64::NEG_INFINITY,
        mean: 0.0,
        std: 0.0,
        stuck: (0, 0),
        clipped: None,
    };
    let (mut have, mut sum) = (0.0, 0.0);
    let mut few: HashSet<u64> = HashSet::new();
    let mut run = (0, 0);
    // Je Wert am Rand die längste Folge
    let mut ends = [(f64::NAN, 0, 0); 2];
    for (i, &v) in y.iter().enumerate() {
        if !v.is_finite() {
            c.missing += 1;
            run.1 = 0;
            continue;
        }
        have += 1.0;
        let d = v - c.mean;
        c.mean += d / have;
        sum += d * (v - c.mean);
        (c.min, c.max) = (c.min.min(v), c.max.max(v));
        if few.len() <= 20 {
            few.insert(v.to_bits());
        }
        run = if run.1 > 0 && y[i - 1] == v { (run.0, run.1 + 1) } else { (i, 1) };
        if run.1 > c.stuck.1 {
            c.stuck = run;
        }
        for (end, edge) in ends.iter_mut().zip([c.min, c.max]) {
            if edge != end.0 {
                *end = (edge, 0, 0);
            }
            if v == edge && run.1 > end.2 {
                *end = (edge, run.0, run.1);
            }
        }
    }
    if have > 1.0 {
        c.std = (sum / (have - 1.0)).sqrt();
    }
    // Zustände und Zähler mit wenigen Stufen stehen immer lange auf einem Wert.
    let top = if ends[1].2 >= ends[0].2 { ends[1] } else { ends[0] };
    if few.len() > 20 && top.2 >= 10 {
        c.clipped = Some((top.1, top.2));
    }
    c
}

/// Befund zur Zeitachse
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Clock {
    /// Mittlerer Abstand zweier Werte (Median)
    pub step: f64,
    /// Anteil der Abstände, die um mehr als 10 % abweichen
    pub uneven: f64,
    /// So oft läuft die Achse zurück.
    pub back: usize,
    /// So oft kommt derselbe Wert zweimal nacheinander vor.
    pub same: usize,
    /// Abstände über dem Anderthalbfachen: Stelle davor und Zahl der Werte, die dort fehlen dürften
    pub gaps: Vec<(usize, u64)>,
}

pub fn clock(x: &[f64]) -> Option<Clock> {
    let mut d: Vec<f64> = x.windows(2).map(|w| w[1] - w[0]).filter(|d| *d > 0.0 && d.is_finite()).collect();
    if d.len() < 2 {
        return None;
    }
    let step = median(&mut d);
    let mut c = Clock { step, uneven: d.iter().filter(|d| (*d / step - 1.0).abs() > 0.1).count() as f64 / d.len() as f64, ..Default::default() };
    // Zählt die Uhr gröber als die Messung, folgt auf gleiche Werte ein größerer Schritt. Das ist keine Lücke.
    let mut same = 0;
    for (i, w) in x.windows(2).enumerate() {
        let d = w[1] - w[0];
        if d == 0.0 {
            (c.same, same) = (c.same + 1, same + 1);
            continue;
        }
        if d < 0.0 {
            c.back += 1;
        }
        let lost = (d / step).round() - 1.0 - same as f64;
        if d > 1.5 * step && lost >= 1.0 {
            c.gaps.push((i, lost as u64));
        }
        same = 0;
    }
    Some(c)
}

// ---- Mittelkurve -------------------------------------------------------------------------

/// Mittel mehrerer Kurven an gemeinsamen Stellen
#[derive(Clone, Debug, Default)]
pub struct Band {
    pub mean: Vec<f64>,
    /// Standardabweichung zwischen den Kurven; bei einer einzigen Kurve `NAN`
    pub std: Vec<f64>,
    pub min: Vec<f64>,
    pub max: Vec<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct Mean {
    pub x: Vec<f64>,
    /// Ein Band, oder Hinweg und Rückweg getrennt
    pub bands: Vec<Band>,
    pub curves: usize,
}

type Points = Vec<[f64; 2]>;

/// Hinweg und Rückweg: Die Kurve kehrt dort um, wo sie am weitesten vom Anfang entfernt ist.
fn ways(p: &[[f64; 2]], split: bool) -> Vec<&[[f64; 2]]> {
    if !split || p.is_empty() {
        return vec![p];
    }
    let far = |i: &usize| (p[*i][0] - p[0][0]).abs();
    let turn = (0..p.len()).max_by(|a, b| far(a).total_cmp(&far(b))).unwrap_or(0);
    vec![&p[..=turn], &p[turn..]]
}

/// Werte an `n` gleichmäßigen Stellen. Punkte dazwischen werden gemittelt, das verträgt auch ein zitterndes X.
fn sample(p: &[[f64; 2]], lo: f64, hi: f64, n: usize) -> Vec<f64> {
    let w = (hi - lo) / (n - 1) as f64;
    let mut sum = vec![[0.0; 3]; n];
    for [x, y] in p {
        let k = ((x - lo) / w).round();
        if k >= 0.0 && k < n as f64 {
            let s = &mut sum[k as usize];
            *s = [s[0] + x, s[1] + y, s[2] + 1.0];
        }
    }
    let full: Points = sum.iter().filter(|s| s[2] > 0.0).map(|s| [s[0] / s[2], s[1] / s[2]]).collect();
    if full.is_empty() {
        return vec![f64::NAN; n];
    }
    let (first, last) = (full[0], full[full.len() - 1]);
    (0..n)
        .map(|i| {
            let x = lo + w * i as f64;
            if x < first[0] || x > last[0] {
                let edge = if x < first[0] { first } else { last };
                return if (x - edge[0]).abs() <= w { edge[1] } else { f64::NAN };
            }
            let k = full.partition_point(|p| p[0] <= x).clamp(1, full.len().max(2) - 1);
            let Some((a, b)) = full.get(k - 1).zip(full.get(k)) else { return first[1] };
            if b[0] > a[0] { a[1] + (b[1] - a[1]) * (x - a[0]) / (b[0] - a[0]) } else { a[1] }
        })
        .collect()
}

fn clean(curves: &[(&[f64], &[f64])]) -> Vec<Points> {
    curves.iter().map(|(x, y)| x.iter().zip(*y).filter(|(x, y)| x.is_finite() && y.is_finite()).map(|(x, y)| [*x, *y]).collect()).collect()
}

/// Bereich, den alle Kurven abdecken, auf jedem ihrer Wege
fn shared(curves: &[Points], split: bool) -> Result<(f64, f64), String> {
    let (mut lo, mut hi) = (f64::NEG_INFINITY, f64::INFINITY);
    for w in curves.iter().flat_map(|c| ways(c, split)) {
        let (a, b) = w.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |m, p| (m.0.min(p[0]), m.1.max(p[0])));
        (lo, hi) = (lo.max(a), hi.min(b));
    }
    if lo < hi && lo.is_finite() && hi.is_finite() { Ok((lo, hi)) } else { Err("Die Kurven haben keinen gemeinsamen Bereich in X.".into()) }
}

/// Mittelt Wiederholungen an `n` Stellen im gemeinsamen Bereich.
pub fn mean(curves: &[(&[f64], &[f64])], n: usize, split: bool) -> Result<Mean, String> {
    let curves = clean(curves);
    let (lo, hi) = shared(&curves, split)?;
    let n = n.max(2);
    let bands = (0..if split { 2 } else { 1 })
        .map(|w| {
            let all: Vec<Vec<f64>> = curves.iter().map(|c| sample(ways(c, split)[w], lo, hi, n)).collect();
            let mut b = Band::default();
            for i in 0..n {
                let v: Vec<f64> = all.iter().map(|c| c[i]).filter(|v| v.is_finite()).collect();
                let m = v.iter().sum::<f64>() / v.len() as f64;
                b.mean.push(m);
                b.std.push(if v.len() > 1 { (v.iter().map(|v| (v - m).powi(2)).sum::<f64>() / (v.len() - 1) as f64).sqrt() } else { f64::NAN });
                b.min.push(v.iter().copied().fold(f64::NAN, f64::min));
                b.max.push(v.iter().copied().fold(f64::NAN, f64::max));
            }
            b
        })
        .collect();
    Ok(Mean { x: (0..n).map(|i| lo + (hi - lo) * i as f64 / (n - 1) as f64).collect(), bands, curves: curves.len() })
}

// ---- Kennlinie ---------------------------------------------------------------------------

/// Kennwerte eines Sensors: X ist die bekannte Größe, Y sein Signal. Prozente beziehen sich auf die Signalspanne.
#[derive(Clone, Debug)]
pub struct Characteristic {
    /// Ausgleichsgerade Signal über Größe
    pub line: Regression,
    /// Signaländerung je Einheit der Größe
    pub slope: f64,
    /// Signal bei Größe 0
    pub zero: f64,
    pub range: (f64, f64),
    /// Änderung des Signals entlang der Geraden über den Bereich
    pub span: f64,
    /// Größte Abweichung des Mittels von der Geraden
    pub linearity: f64,
    /// Größter Abstand zwischen Hinweg und Rückweg
    pub hysteresis: Option<f64>,
    /// Größte Standardabweichung zwischen den Wiederholungen
    pub repeat: Option<f64>,
    /// Größe aus dem Signal
    pub inverse: Regression,
    /// Streuung und größter Fehler der umgerechneten Größe
    pub error: (f64, f64),
    pub mean: Mean,
}

/// Wertet die Kennlinie an 200 gleichmäßig verteilten Stellen aus, damit Haltezeiten nicht stärker zählen.
pub fn characteristic(curves: &[(&[f64], &[f64])], split: bool, model: Model) -> Result<Characteristic, String> {
    const N: usize = 200;
    let m = mean(curves, N, split)?;
    let (lo, hi) = (m.x[0], m.x[N - 1]);
    let points: Points = clean(curves)
        .iter()
        .flat_map(|c| ways(c, split).into_iter().flat_map(|w| m.x.iter().copied().zip(sample(w, lo, hi, N))).collect::<Vec<_>>())
        .filter(|p| p.1.is_finite())
        .map(|(x, y)| [x, y])
        .collect();
    let line = regression(&points, Model::Linear)?;
    let f = line.factors(0.0);
    let span = (f[1] * (hi - lo)).abs();
    if span <= 0.0 {
        return Err("Das Signal hängt nicht von X ab.".into());
    }
    let most = |v: &mut dyn Iterator<Item = f64>| v.filter(|v| v.is_finite()).fold(0.0, f64::max) / span * 100.0;
    let middle = |i: usize| m.bands.iter().map(|b| b.mean[i]).sum::<f64>() / m.bands.len() as f64;
    let linearity = most(&mut (0..N).map(|i| (middle(i) - line.at(m.x[i])).abs()));
    let hysteresis = split.then(|| most(&mut (0..N).map(|i| (m.bands[0].mean[i] - m.bands[1].mean[i]).abs())));
    let repeat = (curves.len() > 1).then(|| most(&mut m.bands.iter().flat_map(|b| b.std.iter().copied())));
    let back: Points = points.iter().map(|p| [p[1], p[0]]).collect();
    let inverse = regression(&back, model)?;
    let worst = back.iter().map(|p| (inverse.at(p[0]) - p[1]).abs()).fold(0.0, f64::max);
    Ok(Characteristic {
        slope: f[1],
        zero: f[0],
        range: (lo, hi),
        span,
        linearity,
        hysteresis,
        repeat,
        error: (inverse.rest, worst),
        line,
        inverse,
        mean: m,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auffaelligkeiten_finden() {
        let mut y: Vec<f64> = (0..1000).map(|i| (f64::from(i) * 0.01).sin()).collect();
        assert!(check(&y).notes().is_empty(), "{:?}", check(&y));
        (y[3], y[4]) = (f64::NAN, f64::NAN);
        y[500..600].fill(0.25);
        let c = check(&y);
        assert_eq!((c.missing, c.stuck), (2, (500, 100)));
        assert_eq!(c.notes().len(), 2);
        // Übersteuert: Der Höchstwert steht mehrere Werte lang an.
        let y: Vec<f64> = (0..1000).map(|i| (f64::from(i) * 0.01).sin().min(0.8)).collect();
        assert!(check(&y).clipped.is_some_and(|c| c.1 > 100) && check(&y).notes()[0].contains("übersteuert"));
        // Schalter und Konstanten sind kein Fehler dieser Art.
        let y: Vec<f64> = (0..1000).map(|i| f64::from(i / 500)).collect();
        assert!(check(&y).clipped.is_none());
        assert_eq!(check(&[2.0; 9]).notes(), ["überall gleich"]);
        assert_eq!(check(&[f64::NAN; 3]).notes(), ["enthält keine Zahlen"]);
    }

    #[test]
    fn luecken_der_zeitachse() {
        let mut x: Vec<f64> = (0..100).map(|i| f64::from(i) * 0.5).collect();
        assert_eq!(clock(&x), Some(Clock { step: 0.5, ..Default::default() }));
        x.drain(40..45);
        x[10] = x[9];
        let c = clock(&x).unwrap();
        assert_eq!((c.gaps.clone(), c.same, c.back), (vec![(39, 5)], 1, 0).clone(), "{c:?}");
        x.swap(60, 61);
        assert_eq!(clock(&x).unwrap().back, 1);
        assert!(clock(&[1.0]).is_none());
    }

    #[test]
    fn mittel_aus_wiederholungen() {
        // Verschieden dicht abgetastet, eine Kurve liegt höher.
        let curve = |n: usize, up: f64| -> (Vec<f64>, Vec<f64>) { (0..n).map(|i| i as f64 * 10.0 / (n - 1) as f64).map(|x| (x, 2.0 * x + up)).unzip() };
        let (a, b, c) = (curve(50, 0.0), curve(333, 1.0), curve(5000, 2.0));
        let m = mean(&[(&a.0, &a.1), (&b.0, &b.1), (&c.0, &c.1)], 101, false).unwrap();
        assert_eq!((m.x.len(), m.bands.len(), m.curves), (101, 1, 3));
        for i in 0..101 {
            let b = &m.bands[0];
            assert!((b.mean[i] - 2.0 * m.x[i] - 1.0).abs() < 0.03 && (b.std[i] - 1.0).abs() < 0.03, "{i} {} {}", b.mean[i], b.std[i]);
        }
        assert!(mean(&[(&[0.0, 1.0], &[0.0, 1.0]), (&[2.0, 3.0], &[0.0, 1.0])], 10, false).is_err());
    }

    #[test]
    fn kennlinie_mit_hysterese() {
        // 0 → 100 → 0, auf dem Rückweg in der Mitte 4 höher, Empfindlichkeit 2, Nullpunkt 10
        let run = |off: f64| -> (Vec<f64>, Vec<f64>) {
            (0..=2000)
                .map(|i| {
                    let x = if i <= 1000 { f64::from(i) / 10.0 } else { f64::from(2000 - i) / 10.0 };
                    let loops = if i > 1000 { 4.0 * (1.0 - ((x - 50.0) / 50.0).powi(2)) } else { 0.0 };
                    (x, 10.0 + 2.0 * x + loops + off)
                })
                .unzip()
        };
        let (a, b) = (run(0.0), run(1.0));
        let c = characteristic(&[(&a.0, &a.1), (&b.0, &b.1)], true, Model::Linear).unwrap();
        assert!((c.slope - 2.0).abs() < 0.01 && (c.span - 200.0).abs() < 1.0, "{} {}", c.slope, c.span);
        assert!((c.hysteresis.unwrap() - 2.0).abs() < 0.05, "{:?}", c.hysteresis);
        assert!((c.repeat.unwrap() - 0.5f64.sqrt() / 2.0).abs() < 0.02, "{:?}", c.repeat);
        assert!(c.linearity > 0.4 && c.linearity < 1.0, "{}", c.linearity);
        // Umkehrung: Aus dem Signal wird wieder die Größe.
        assert!((c.inverse.at(10.0 + 2.0 * 50.0 + 2.5) - 50.0).abs() < 1.0 && c.error.1 < 2.5, "{:?}", c.error);
        assert!(characteristic(&[(&a.0, &vec![1.0; a.0.len()])], true, Model::Linear).is_err());
    }
}
