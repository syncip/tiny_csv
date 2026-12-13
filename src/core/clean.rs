//! Ausreißer und Glättung für Heatmap und 3D.
//!
//! Ausreißer werden je Profil an den Originalwerten gesucht, also bevor Zeilen zusammengefasst werden.
//! Geglättet wird das fertige Raster; alle Fenster zählen in Messpunkten und nicht in Bildpunkten.

use super::grid::Raster;
use crate::dsp;
use rayon::prelude::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Method {
    /// Abstand vom gleitenden Median, gemessen an der Streuung im Fenster
    Hampel { window: usize, limit: f32 },
    /// Abstand vom Median des Profils, gemessen an der mittleren absoluten Abweichung (MAD)
    Mad { limit: f32 },
    /// Abstand vom Mittelwert des Profils in Standardabweichungen
    Sigma { limit: f32 },
    /// Außerhalb der Quartile plus Vielfaches des Quartilsabstands (Boxplot)
    Iqr { factor: f32 },
    /// Kurze Spitzen: springt um mehr als `height` weg und ist nach höchstens `width` Punkten zurück
    Spike { height: f32, width: usize },
}

impl Method {
    /// Name, Voreinstellung und Erklärung
    pub const ALL: [(&'static str, Method, &'static str); 5] = [
        (
            "Hampel (gleitender Median)",
            Method::Hampel { window: 11, limit: 3.0 },
            "Vergleicht jeden Punkt mit dem Median seiner Nachbarn. Gute erste Wahl, auch bei geneigten oder gewölbten Profilen.",
        ),
        (
            "MAD (robuster z-Wert)",
            Method::Mad { limit: 3.5 },
            "Vergleicht mit dem Median des ganzen Profils. Geeignet für ebene Profile mit vielen Ausreißern.",
        ),
        (
            "Standardabweichung (z-Wert)",
            Method::Sigma { limit: 3.0 },
            "Vergleicht mit dem Mittelwert des ganzen Profils. Geeignet für normalverteilte Werte mit wenigen Ausreißern.",
        ),
        (
            "Quartilsabstand (IQR)",
            Method::Iqr { factor: 1.5 },
            "Grenzen wie beim Boxplot. Üblich sind 1,5 für Ausreißer und 3 für extreme Ausreißer.",
        ),
        (
            "Spitzen (Sprunghöhe)",
            Method::Spike { height: 1.0, width: 3 },
            "Entfernt kurze Spitzen, deren Höhe du vorgibst. Echte Kanten und Stufen bleiben erhalten.",
        ),
    ];

    pub fn index(&self) -> usize {
        Self::ALL.iter().position(|m| std::mem::discriminant(&m.1) == std::mem::discriminant(self)).unwrap_or(0)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Side {
    Both,
    Up,
    Down,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Replace {
    Gap,
    Linear,
    Median,
    /// Auf die überschrittene Grenze setzen
    Limit,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Clean {
    pub method: Method,
    pub side: Side,
    pub replace: Replace,
    /// Kleinere Abweichungen gelten nie als Ausreißer
    pub tolerance: f32,
    /// Nachbarpunkte, die mit entfernt werden
    pub grow: usize,
}

impl Default for Clean {
    fn default() -> Self {
        Self { method: Method::ALL[0].1, side: Side::Both, replace: Replace::Linear, tolerance: 0.0, grow: 0 }
    }
}

/// Wiederverwendeter Speicher je Rechenkern
#[derive(Default)]
pub struct Work {
    bad: Vec<bool>,
    /// Erlaubter Bereich je Punkt
    lim: Vec<(f32, f32)>,
    sorted: Vec<f32>,
    win: Vec<f32>,
}

fn middle(v: &mut [f32]) -> f32 {
    let m = v.len() / 2;
    *v.select_nth_unstable_by(m, f32::total_cmp).1
}

/// Median und Streuung (MAD, umgerechnet auf Standardabweichungen)
fn spread(v: &mut [f32]) -> (f32, f32) {
    let med = middle(v);
    v.iter_mut().for_each(|x| *x = (*x - med).abs());
    let mad = middle(v);
    // Bei überwiegend gleichen Werten ist der MAD null; dann zählt die mittlere Abweichung.
    let s = if mad > 0.0 { mad * 1.4826 } else { v.iter().sum::<f32>() / v.len() as f32 * 1.2533 };
    (med, s)
}

impl Clean {
    /// Bereinigt ein Profil und liefert die Zahl der entfernten Werte. Vorhandene Lücken bleiben.
    pub fn apply(&self, z: &mut [f32], w: &mut Work) -> usize {
        let n = z.len();
        w.sorted.clear();
        w.sorted.extend(z.iter().copied().filter(|v| v.is_finite()));
        if w.sorted.len() < 3 {
            return 0;
        }
        w.bad.clear();
        w.bad.resize(n, false);
        w.lim.clear();
        let tol = self.tolerance.max(0.0);
        let same = |mid: f32, d: f32| (mid - d.max(tol), mid + d.max(tol));
        match self.method {
            Method::Hampel { window, limit } => {
                let half = (window / 2).max(1);
                // Das Fenster bleibt sortiert und wandert mit; die Streuung wird nur bei Verdacht berechnet.
                let win = &mut w.win;
                win.clear();
                let put = |win: &mut Vec<f32>, v: f32| {
                    if v.is_finite() {
                        let at = win.iter().position(|x| *x >= v).unwrap_or(win.len());
                        win.insert(at, v);
                    }
                };
                z[..half.min(n)].iter().for_each(|v| put(win, *v));
                let scale = (limit * 1.4826).max(1e-6);
                for i in 0..n {
                    if i + half < n {
                        put(win, z[i + half]);
                    }
                    if let Some(old) = i.checked_sub(half + 1).map(|k| z[k]).filter(|v| v.is_finite()) {
                        if let Some(at) = win.iter().position(|x| *x == old) {
                            win.remove(at);
                        }
                    }
                    let free = (f32::NEG_INFINITY, f32::INFINITY);
                    if win.len() < 3 || !z[i].is_finite() {
                        w.lim.push(free);
                        continue;
                    }
                    let med = win[win.len() / 2];
                    let d = (z[i] - med).abs();
                    let near = win.iter().filter(|x| (**x - med).abs() * scale < d).count();
                    if d <= tol || near <= win.len() / 2 {
                        w.lim.push(free);
                        continue;
                    }
                    w.sorted.clear();
                    w.sorted.extend_from_slice(win);
                    let s = spread(&mut w.sorted).1;
                    w.lim.push(same(med, limit * s));
                }
            }
            Method::Mad { limit } => {
                let (med, s) = spread(&mut w.sorted);
                w.lim.resize(n, same(med, limit * s));
            }
            Method::Sigma { limit } => {
                let k = w.sorted.len() as f64;
                let mean = w.sorted.iter().map(|v| *v as f64).sum::<f64>() / k;
                let var = w.sorted.iter().map(|v| (*v as f64 - mean).powi(2)).sum::<f64>() / (k - 1.0);
                w.lim.resize(n, same(mean as f32, limit * var.sqrt() as f32));
            }
            Method::Iqr { factor } => {
                w.sorted.sort_unstable_by(f32::total_cmp);
                let at = |q: f32| {
                    let p = q * (w.sorted.len() - 1) as f32;
                    let (i, f) = (p as usize, p.fract());
                    w.sorted[i] + (w.sorted[(i + 1).min(w.sorted.len() - 1)] - w.sorted[i]) * f
                };
                let (a, b) = (at(0.25), at(0.75));
                let d = factor * (b - a);
                let mid = (a + b) / 2.0;
                w.lim.resize(n, ((a - d).min(mid - tol), (b + d).max(mid + tol)));
            }
            Method::Spike { height, width } => {
                w.lim.resize(n, (f32::NEG_INFINITY, f32::INFINITY));
                let h = height.max(tol);
                let mut last: Option<f32> = None;
                let mut i = 0;
                while i < n {
                    let v = z[i];
                    if !v.is_finite() {
                        i += 1;
                        continue;
                    }
                    if let Some(l) = last.filter(|l| (v - l).abs() > h) {
                        // Zurück auf dem alten Niveau? Sonst ist es eine echte Stufe.
                        let back = (i + 1..(i + width.max(1) + 1).min(n)).find(|&k| (z[k] - l).abs() <= h);
                        if let Some(k) = back {
                            w.lim[i..k].fill((l - h, l + h));
                            i = k;
                            continue;
                        }
                    }
                    last = Some(v);
                    i += 1;
                }
            }
        }
        let mut count = 0;
        for ((v, b), l) in z.iter().zip(&mut w.bad).zip(&w.lim) {
            *b = match self.side {
                Side::Both => *v < l.0 || *v > l.1,
                Side::Up => *v > l.1,
                Side::Down => *v < l.0,
            };
            count += *b as usize;
        }
        if count == 0 {
            return 0;
        }
        if self.grow > 0 && self.replace != Replace::Limit {
            let hits: Vec<usize> = (0..n).filter(|&i| w.bad[i]).collect();
            for i in hits {
                for k in i.saturating_sub(self.grow)..(i + self.grow + 1).min(n) {
                    w.bad[k] |= z[k].is_finite();
                }
            }
            count = w.bad.iter().filter(|b| **b).count();
        }
        if self.replace == Replace::Limit {
            for i in (0..n).filter(|&i| w.bad[i]) {
                z[i] = z[i].clamp(w.lim[i].0, w.lim[i].1);
            }
            return count;
        }
        // Erst alle Stellen leeren, damit kein Ausreißer in einen Ersatzwert eingeht.
        for i in (0..n).filter(|&i| w.bad[i]) {
            z[i] = f32::NAN;
        }
        if self.replace == Replace::Gap {
            return count;
        }
        let mut i = 0;
        while i < n {
            if !w.bad[i] {
                i += 1;
                continue;
            }
            let end = (i..n).find(|&k| !w.bad[k]).unwrap_or(n);
            let left = (0..i).rev().find(|&k| z[k].is_finite());
            let right = (end..n).find(|&k| z[k].is_finite());
            if self.replace == Replace::Median {
                w.win.clear();
                w.win.extend(z[..i].iter().rev().copied().filter(|v| v.is_finite()).take(3));
                w.win.extend(z[end..].iter().copied().filter(|v| v.is_finite()).take(3));
                if !w.win.is_empty() {
                    let m = middle(&mut w.win);
                    w.lim[i..end].fill((m, m));
                } else {
                    w.lim[i..end].fill((f32::NAN, f32::NAN));
                }
            } else {
                for k in i..end {
                    let v = match (left, right) {
                        (Some(a), Some(b)) => z[a] + (z[b] - z[a]) * (k - a) as f32 / (b - a) as f32,
                        (Some(a), None) => z[a],
                        (None, Some(b)) => z[b],
                        _ => f32::NAN,
                    };
                    w.lim[k] = (v, v);
                }
            }
            i = end;
        }
        for i in (0..n).filter(|&i| w.bad[i]) {
            z[i] = w.lim[i].0;
        }
        count
    }
}

/// Glättung und Filter über die Fläche. Fenster in Messpunkten in X und Y; 1 lässt die Richtung aus.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Smooth {
    Mean([f64; 2]),
    Gauss([f64; 2]),
    Median([f64; 2]),
    SavGol {
        size: [f64; 2],
        order: usize,
    },
    /// Grenzwellenlänge: Kürzere Wellen verschwinden (Gauß-Filter nach ISO 16610)
    Lowpass([f64; 2]),
    /// Längere Wellen verschwinden, z. B. Welligkeit und Form
    Highpass([f64; 2]),
    Bandpass {
        short: f64,
        long: f64,
    },
}

/// Streuung des Gauß-Filters, der eine Welle der Länge 1 auf die Hälfte dämpft
const CUTOFF: f64 = 0.187_390_6;

impl Smooth {
    pub const ALL: [(&'static str, Smooth, &'static str); 7] = [
        ("Gleitender Mittelwert", Smooth::Mean([5.0, 5.0]), "Mittelt über ein rechteckiges Fenster."),
        ("Gauß", Smooth::Gauss([5.0, 5.0]), "Mittelt mit glockenförmiger Gewichtung. Glättet weicher als der Mittelwert."),
        ("Median", Smooth::Median([5.0, 5.0]), "Unterdrückt einzelne Störungen und erhält Kanten."),
        ("Savitzky-Golay", Smooth::SavGol { size: [11.0, 1.0], order: 2 }, "Glättet mit einem Polynom und erhält Höhe und Breite von Spitzen."),
        ("Tiefpass", Smooth::Lowpass([50.0, 50.0]), "Entfernt Wellen, die kürzer als die Grenzwellenlänge sind, z. B. Rauheit."),
        ("Hochpass", Smooth::Highpass([200.0, 200.0]), "Entfernt Wellen, die länger als die Grenzwellenlänge sind, z. B. Welligkeit und Form."),
        ("Bandpass", Smooth::Bandpass { short: 10.0, long: 200.0 }, "Lässt nur Wellen zwischen beiden Längen übrig."),
    ];
    /// So viele Einträge aus `ALL` gehören zum Glätten, der Rest sind Filter.
    pub const SMOOTHERS: usize = 4;

    pub fn index(&self) -> usize {
        Self::ALL.iter().position(|m| std::mem::discriminant(&m.1) == std::mem::discriminant(self)).unwrap_or(0)
    }

    /// Wie weit die Rechnung über den Bildrand hinaus Werte braucht
    fn reach(&self) -> [f64; 2] {
        match *self {
            Smooth::Mean(s) | Smooth::Median(s) | Smooth::SavGol { size: s, .. } => s.map(|s| s / 2.0),
            Smooth::Gauss(s) => s.map(|s| s * 0.75),
            Smooth::Lowpass(s) | Smooth::Highpass(s) => s.map(|s| s * 0.6),
            Smooth::Bandpass { long, .. } => [long * 0.6; 2],
        }
    }

    pub fn apply(&self, r: &mut Raster) {
        // Bildpunkte je Messpunkt
        let k = [r.w as f64 / (r.rect.x1 - r.rect.x0), r.h as f64 / (r.rect.y1 - r.rect.y0)];
        let px = |s: [f64; 2]| [s[0] * k[0], s[1] * k[1]];
        let on = |s: [f64; 2], i: usize| if s[i] > 1.0 { s[i] * k[i] } else { 0.0 };
        match *self {
            Smooth::Mean(s) => {
                let half = [0, 1].map(|i| ((on(s, i) - 1.0) / 2.0).round().max(0.0) as usize);
                blur(r, [vec![half[0]], vec![half[1]]]);
            }
            // Ein Gauß-Fenster reicht über rund vier Streuungen.
            Smooth::Gauss(s) => gauss(r, [on(s, 0) / 4.0, on(s, 1) / 4.0]),
            Smooth::Median(s) => median(r, [0, 1].map(|i| ((on(s, i) - 1.0) / 2.0).round().max(0.0) as usize)),
            Smooth::SavGol { size, order } => savgol(r, px(size), [size[0] > 1.0, size[1] > 1.0], order),
            Smooth::Lowpass(s) => gauss(r, [on(s, 0) * CUTOFF, on(s, 1) * CUTOFF]),
            Smooth::Highpass(s) => high(r, [on(s, 0) * CUTOFF, on(s, 1) * CUTOFF]),
            Smooth::Bandpass { short, long } => {
                let (a, b) = (short.min(long), short.max(long));
                gauss(r, px([a * CUTOFF; 2]));
                high(r, px([b * CUTOFF; 2]));
            }
        }
    }
}

/// Wie weit alle Schritte zusammen über den Rand hinaus lesen
pub fn reach(steps: &[Smooth]) -> [f64; 2] {
    steps.iter().map(Smooth::reach).fold([0.0; 2], |a, b| [a[0] + b[0], a[1] + b[1]])
}

pub fn smooth(r: &mut Raster, steps: &[Smooth]) {
    if r.w > 0 && r.h > 0 {
        steps.iter().for_each(|s| s.apply(r));
    }
}

fn high(r: &mut Raster, sigma: [f64; 2]) {
    let raw = r.vals.clone();
    gauss(r, sigma);
    r.vals.par_iter_mut().zip(raw).for_each(|(v, z)| *v = z - *v);
}

/// Drei Durchgänge mit gleitendem Mittel nähern die Glockenkurve an; die Rechenzeit hängt nicht vom Fenster ab.
fn gauss(r: &mut Raster, sigma: [f64; 2]) {
    let boxes = sigma.map(|s| {
        // Breiten so wählen, dass die Streuung der drei Fenster zusammen s² ergibt.
        let ideal = (4.0 * s * s + 1.0).sqrt();
        let lo = ((ideal - 1.0) / 2.0).floor().max(0.0) as usize;
        let w = (2 * lo + 1) as f64;
        let n = ((12.0 * s * s - 3.0 * w * w - 12.0 * w - 9.0) / (-4.0 * w - 4.0)).round().clamp(0.0, 3.0) as usize;
        (0..3).map(|i| if i < n { lo } else { lo + 1 }).filter(|_| s > 0.2).collect()
    });
    blur(r, boxes);
}

/// Gleitende Mittel mit den angegebenen halben Breiten in X und Y. Lücken zählen nicht mit und bleiben Lücken.
fn blur(r: &mut Raster, half: [Vec<usize>; 2]) {
    if half.iter().all(|h| h.iter().all(|h| *h == 0)) {
        return;
    }
    let gap: Vec<bool> = r.vals.iter().map(|v| v.is_nan()).collect();
    // Werte und Gewichte getrennt glätten: So verfälschen Lücken die Nachbarn nicht.
    let holes = gap.iter().any(|g| *g);
    // Um einen Bezugswert verschieben, damit große Nullpunkte keine Stellen kosten.
    let base = r.vals.iter().copied().find(|v| v.is_finite()).unwrap_or(0.0);
    let mut v: Vec<f32> = r.vals.iter().map(|v| if v.is_nan() { 0.0 } else { v - base }).collect();
    let mut w: Vec<f32> = if holes { gap.iter().map(|g| !*g as u8 as f32).collect() } else { vec![] };
    for plane in [&mut v, &mut w].into_iter().filter(|p| !p.is_empty()) {
        for &h in half[0].iter().filter(|h| **h > 0) {
            plane.par_chunks_mut(r.w).for_each_init(Vec::new, |sum, row| slide(row, h, sum));
        }
        if half[1].iter().any(|h| *h > 0) {
            let mut t = turn(plane, r.w, r.h);
            for &h in half[1].iter().filter(|h| **h > 0) {
                t.par_chunks_mut(r.h).for_each_init(Vec::new, |sum, row| slide(row, h, sum));
            }
            *plane = turn(&t, r.h, r.w);
        }
    }
    for (i, out) in r.vals.iter_mut().enumerate() {
        *out = match holes {
            _ if gap[i] => f32::NAN,
            true => v[i] / w[i] + base,
            false => v[i] + base,
        };
    }
}

/// Gleitendes Mittel; am Rand wird das Fenster schmaler.
fn slide(v: &mut [f32], half: usize, sum: &mut Vec<f64>) {
    sum.clear();
    sum.push(0.0);
    let mut s = 0.0;
    for x in v.iter() {
        s += *x as f64;
        sum.push(s);
    }
    let n = v.len();
    for (i, x) in v.iter_mut().enumerate() {
        let (a, b) = (i.saturating_sub(half), (i + half + 1).min(n));
        *x = ((sum[b] - sum[a]) / (b - a) as f64) as f32;
    }
}

fn turn(v: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0.0; v.len()];
    out.par_chunks_mut(h).enumerate().for_each(|(x, col)| {
        for (y, o) in col.iter_mut().enumerate() {
            *o = v[y * w + x];
        }
    });
    out
}

fn median(r: &mut Raster, half: [usize; 2]) {
    if half == [0, 0] {
        return;
    }
    // Sehr große Fenster werden aus höchstens 15 × 15 verteilten Punkten geschätzt.
    let step = half.map(|h| (2 * h + 1).div_ceil(15));
    let (w, h, old) = (r.w, r.h, r.vals.clone());
    r.vals.par_chunks_mut(w).enumerate().for_each_init(Vec::new, |win, (y, row)| {
        for (x, o) in row.iter_mut().enumerate().filter(|(_, o)| o.is_finite()) {
            win.clear();
            // Vom Punkt aus zählen, damit das Fenster in beide Richtungen gleich weit reicht.
            let line = |c: usize, half: usize, step: usize, n: usize| {
                let k = (half / step) as isize;
                (-k..=k).map(move |i| c as isize + i * step as isize).filter(move |p| (0..n as isize).contains(p)).map(|p| p as usize)
            };
            for j in line(y, half[1], step[1], h) {
                win.extend(line(x, half[0], step[0], w).map(|i| old[j * w + i]).filter(|v| v.is_finite()));
            }
            *o = middle(win);
        }
    });
}

fn savgol(r: &mut Raster, size: [f64; 2], on: [bool; 2], order: usize) {
    let run = |vals: &mut Vec<f32>, w: usize, size: f64| {
        let window = (size.round() as usize) | 1;
        if window < order + 2 {
            return; // feiner als ein Bildpunkt
        }
        let step = dsp::Step::SavGol { window: window.min(if w % 2 == 0 { w.saturating_sub(1) } else { w }), order };
        vals.par_chunks_mut(w).for_each(|row| {
            let mut y: Vec<f64> = row.iter().map(|v| *v as f64).collect();
            if y.len() > order + 2 && dsp::apply(&[], &mut y, std::slice::from_ref(&step), f64::NAN).is_ok() {
                row.iter_mut().zip(y).for_each(|(o, v)| *o = v as f32);
            }
        });
    };
    if on[0] {
        run(&mut r.vals, r.w, size[0]);
    }
    if on[1] {
        let mut t = turn(&r.vals, r.w, r.h);
        run(&mut t, r.h, size[1]);
        r.vals = turn(&t, r.h, r.w);
    }
}

#[cfg(test)]
mod tests {
    use super::super::grid::Rect;
    use super::*;

    fn run(method: Method, replace: Replace, z: &[f32]) -> (Vec<f32>, usize) {
        let mut z = z.to_vec();
        let n = Clean { method, replace, ..Clean::default() }.apply(&mut z, &mut Work::default());
        (z, n)
    }

    /// Geneigtes Profil mit leichtem Rauschen
    fn slope() -> Vec<f32> {
        (0..200).map(|i| i as f32 * 0.1 + (i * 7 % 5) as f32 * 0.01).collect()
    }

    #[test]
    fn jede_methode_findet_die_spitze() {
        for (name, m, _) in Method::ALL {
            // Auf ebenem Profil findet jede Methode genau die eine Spitze.
            let mut z: Vec<f32> = (0..200).map(|i| 5.0 + (i * 7 % 5) as f32 * 0.01).collect();
            z[80] = 90.0;
            let (out, n) = run(m, Replace::Linear, &z);
            assert_eq!(n, 1, "{name}");
            assert!((out[80] - 5.0).abs() < 0.1, "{name}: {}", out[80]);
            assert!(out.iter().zip(&z).enumerate().all(|(i, (a, b))| i == 80 || a == b), "{name} verändert andere Werte");
        }
    }

    #[test]
    fn hampel_folgt_der_neigung() {
        let mut z = slope();
        z[100] += 2.0; // bleibt unter dem Höchstwert des Profils
        assert_eq!(run(Method::Hampel { window: 11, limit: 3.0 }, Replace::Gap, &z).0.iter().filter(|v| v.is_nan()).count(), 1);
        assert_eq!(run(Method::Mad { limit: 3.5 }, Replace::Gap, &z).1, 0);
    }

    #[test]
    fn hampel_entspricht_der_definition() {
        let mut z: Vec<f32> = (0..500).map(|i| ((i * 7919 % 101) as f32 * 0.37).sin() + if i % 37 == 0 { 5.0 } else { 0.0 }).collect();
        z[200..206].fill(f32::NAN);
        for window in [3, 5, 11, 40] {
            let out = run(Method::Hampel { window, limit: 2.0 }, Replace::Gap, &z).0;
            for i in 0..z.len() {
                let h = window / 2;
                let mut w: Vec<f32> = z[i.saturating_sub(h)..(i + h + 1).min(z.len())].iter().copied().filter(|v| v.is_finite()).collect();
                let bad = w.len() >= 3 && {
                    let (m, s) = spread(&mut w);
                    (z[i] - m).abs() > 2.0 * s
                };
                assert_eq!(out[i].is_nan(), bad || z[i].is_nan(), "Fenster {window}, Punkt {i}");
            }
        }
    }

    #[test]
    fn ersatz_richtung_und_nachbarn() {
        let mut z = vec![1.0f32; 50];
        (z[10], z[20], z[30]) = (9.0, -9.0, f32::NAN);
        let c = Clean { method: Method::Spike { height: 2.0, width: 2 }, ..Clean::default() };
        let go = |c: Clean| {
            let mut z = z.clone();
            (c.apply(&mut z, &mut Work::default()), z)
        };
        let (n, out) = go(Clean { side: Side::Up, ..c });
        assert_eq!((n, out[10], out[20], out[30].is_nan()), (1, 1.0, -9.0, true), "Lücken bleiben Lücken");
        assert_eq!(go(Clean { replace: Replace::Limit, ..c }).1[10], 3.0);
        assert_eq!(go(Clean { replace: Replace::Median, ..c }).1[20], 1.0);
        assert_eq!(go(Clean { grow: 2, replace: Replace::Gap, ..c }).0, 10);
        // Eine Stufe ist keine Spitze.
        let mut step = vec![0.0f32; 30];
        step[15..].fill(8.0);
        assert_eq!(run(c.method, Replace::Gap, &step).1, 0);
    }

    fn raster(w: usize, h: usize, f: impl Fn(usize, usize) -> f32) -> Raster {
        let vals = (0..w * h).map(|i| f(i % w, i / w)).collect();
        Raster { w, h, rect: Rect { x0: 0.0, x1: w as f64, y0: 0.0, y1: h as f64 }, vals }
    }

    fn rms(r: &Raster) -> f32 {
        let mid = |i: &usize| (40..r.w - 40).contains(&(i % r.w)) && (40..r.h - 40).contains(&(i / r.w));
        let v: Vec<f32> = (0..r.vals.len()).filter(mid).map(|i| r.vals[i]).collect();
        (v.iter().map(|v| v * v).sum::<f32>() / v.len() as f32).sqrt()
    }

    #[test]
    fn grenzwellenlaenge_daempft_auf_die_haelfte() {
        let wave = |len: f32| raster(400, 120, move |x, _| (x as f32 / len * std::f32::consts::TAU).sin());
        let before = rms(&wave(40.0));
        for (step, want) in [(Smooth::Lowpass([40.0, 1.0]), 0.5), (Smooth::Highpass([40.0, 1.0]), 0.5), (Smooth::Lowpass([200.0, 1.0]), 0.0)] {
            let mut r = wave(40.0);
            smooth(&mut r, &[step]);
            assert!((rms(&r) / before - want).abs() < 0.03, "{step:?}: {}", rms(&r) / before);
        }
    }

    #[test]
    fn glaetten_erhaelt_ebene_und_luecken() {
        for (name, s, _) in &Smooth::ALL[..Smooth::SMOOTHERS] {
            let mut r = raster(60, 50, |x, y| if (x, y) == (30, 25) { f32::NAN } else { 1000.0 + x as f32 * 0.5 - y as f32 * 0.25 });
            let old = r.clone();
            smooth(&mut r, &[*s]);
            assert!(r.vals[25 * 60 + 30].is_nan(), "{name}");
            for (x, y) in [(10, 10), (45, 20), (20, 40)] {
                let i = y * 60 + x;
                assert!((r.vals[i] - old.vals[i]).abs() < 0.05, "{name}: {} statt {}", r.vals[i], old.vals[i]);
            }
        }
    }

    #[test]
    fn fenster_zaehlt_messpunkte() {
        // Dasselbe Fenster bei halber Auflösung ergibt dasselbe Bild.
        let f = |x: f32| (x / 25.0).sin() * 10.0;
        let mut fine = raster(400, 4, |x, _| f(x as f32 + 0.5));
        let mut half = raster(200, 4, |x, _| f(x as f32 * 2.0 + 1.0));
        half.rect.x1 = 400.0;
        for r in [&mut fine, &mut half] {
            smooth(r, &[Smooth::Gauss([40.0, 1.0])]);
        }
        for x in 30..170 {
            let a = (fine.vals[2 * x] + fine.vals[2 * x + 1]) / 2.0;
            assert!((a - half.vals[x]).abs() < 0.1, "{x}: {a} {}", half.vals[x]);
        }
    }
}
