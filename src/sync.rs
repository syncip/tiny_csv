//! Bringt Messungen zweier Quellen auf dieselbe Zeit: Beginn und Abtastrate finden und umrechnen.
//!
//! Die Quelle hat ihre eigene Zeit, die bei 0 beginnt, notfalls die Zeilennummer. Eine [`Map`] legt sie auf
//! die Zeit des Ziels. Fehlt die Abtastrate oder der gemeinsame Beginn, verrät ihn ein Signal, das beide
//! Dateien gleichartig zeigen, etwa Kraft und Dehnung.

use crate::core::job::Progress;
use rayon::prelude::*;
use rustfft::{FftPlanner, num_complex::Complex64};

/// Zeit im Ziel = `start` + `step` · Zeit der Quelle
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Map {
    pub start: f64,
    pub step: f64,
}

/// Wie gut zwei Signale bei einer Zuordnung übereinstimmen
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Match {
    /// Korrelation; negativ, wenn die Signale gegenläufig sind
    pub r: f64,
    /// Signal des Ziels ≈ `factor` · Signal der Quelle + `offset`
    pub factor: f64,
    pub offset: f64,
    /// Anteil der Quelle, der in die Messdauer des Ziels fällt
    pub inside: f64,
}

/// Wie Werte zwischen den Messpunkten der Quelle entstehen
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Between {
    Linear,
    /// Glatte Kurve durch alle Punkte, ohne über sie hinauszuschwingen
    Smooth,
    /// Mittel aller Werte um den Zeitpunkt, wenn die Quelle schneller misst als das Ziel; sonst linear
    Mean,
    Nearest,
}

/// Was außerhalb der Messdauer der Quelle steht
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Beyond {
    Empty,
    /// Erster und letzter Wert gelten weiter.
    Hold,
    /// Führt den Verlauf am Rand als Gerade fort.
    Line,
}

/// Punkte mit lesbaren Werten und steigender Zeit. `None`, wenn die Zeit dafür zu oft zurückspringt.
pub fn rising(t: &[f64], y: &[f64]) -> Option<(Vec<f64>, Vec<f64>)> {
    let (mut a, mut b): (Vec<f64>, Vec<f64>) = (vec![], vec![]);
    let mut back = 0;
    for (&t, &y) in t.iter().zip(y).filter(|(t, y)| t.is_finite() && y.is_finite()) {
        if a.last().is_some_and(|l| t <= *l) {
            back += 1;
            continue;
        }
        a.push(t);
        b.push(y);
    }
    // Gleiche Zeitstempel kommen vor, wenn die Uhr gröber zählt als die Messung.
    let falls = t.windows(2).filter(|w| w[1] < w[0]).count();
    (a.len() >= 3 && falls * 100 <= t.len() && back < t.len()).then_some((a, b))
}

/// Mittelwerte in `n` gleich breiten Fächern über `lo..hi`; leere Fächer werden überbrückt.
fn bins(t: &[f64], y: &[f64], lo: f64, hi: f64, n: usize) -> Vec<f64> {
    let w = (hi - lo) / n as f64;
    let mut sum = vec![(0.0, 0.0); n];
    for (t, y) in t.iter().zip(y) {
        let k = (((t - lo) / w) as usize).min(n - 1);
        sum[k] = (sum[k].0 + y, sum[k].1 + 1.0);
    }
    let full: Vec<(f64, f64)> = sum.iter().enumerate().filter(|s| s.1.1 > 0.0).map(|(k, s)| (k as f64, s.0 / s.1)).collect();
    let (k, v): (Vec<f64>, Vec<f64>) = full.into_iter().unzip();
    let mut out: Vec<f64> = (0..n).map(|i| linear(&k, &v, i as f64)).collect();
    let mean = out.iter().sum::<f64>() / n as f64;
    out.iter_mut().for_each(|v| *v -= mean);
    out
}

/// Linear zwischen den Punkten, außerhalb der Randwert
fn linear(t: &[f64], y: &[f64], at: f64) -> f64 {
    let k = t.partition_point(|t| *t <= at);
    if k == 0 {
        return y[0];
    }
    if k == t.len() {
        return y[k - 1];
    }
    y[k - 1] + (y[k] - y[k - 1]) * (at - t[k - 1]) / (t[k] - t[k - 1])
}

/// Laufende Summen der Werte und ihrer Quadrate
fn sums(v: &[f64]) -> Vec<[f64; 2]> {
    let mut s = [0.0; 2];
    std::iter::once(s)
        .chain(v.iter().map(|v| {
            s = [s[0] + v, s[1] + v * v];
            s
        }))
        .collect()
}

/// Auch eine halbe Flanke passt auf eine andere. Bei fast gleicher Güte zählt deshalb, wie viel sich deckt.
fn score(r: f64, covered: f64) -> f64 {
    r.abs() - 0.05 * (1.0 - covered)
}

/// Findet, wo die Quelle im Ziel liegt. Mit `step` ist ihre Abtastrate bekannt, sonst wird sie mitgesucht.
pub fn align(a: (&[f64], &[f64]), b: (&[f64], &[f64]), step: Option<f64>, p: &Progress) -> Result<Map, String> {
    const FLAT: &str = "Ein Signal ist überall gleich groß. Wähle eines, das sich ändert.";
    let (ax, ay) = rising(a.0, a.1).ok_or("Die Zeit der Zieldatei steigt nicht durchgehend.")?;
    let (bt, by) = rising(b.0, b.1).ok_or("Die Zeit der Quelldatei steigt nicht durchgehend.")?;
    let varies = |y: &[f64]| y.iter().any(|v| *v != y[0]);
    if !varies(&ay) || !varies(&by) {
        return Err(FLAT.into());
    }
    let (x0, x1) = (ax[0], ax[ax.len() - 1]);
    let (t0, t1) = (bt[0], bt[bt.len() - 1]);
    let (long, short) = (x1 - x0, t1 - t0);

    // Grob: alle Beginne auf einmal, bei freier Abtastrate für viele Längen der Quelle
    let n = step.map_or(2048, |s| (2048.0 * (long / (s * short)).max(1.0)).min(65_536.0) as usize);
    let dx = long / n as f64;
    let lens: Vec<usize> = match step {
        Some(s) => vec![((s * short / dx).round() as usize).clamp(8, 8 * n)],
        None => (0..).map(|k| (0.1 * n as f64 * 1.01f64.powi(k)) as usize).take_while(|l| *l <= 2 * n).collect(),
    };
    let size = (n + lens.iter().max().unwrap()).next_power_of_two();
    let mut planner = FftPlanner::new();
    let (fwd, inv) = (planner.plan_fft_forward(size), planner.plan_fft_inverse(size));
    let spectrum = |v: &[f64]| {
        let mut c: Vec<Complex64> = v.iter().map(|v| Complex64::new(*v, 0.0)).collect();
        c.resize(size, Complex64::default());
        fwd.process(&mut c);
        c
    };
    let grid = bins(&ax, &ay, x0, x1, n);
    let (ga, sa) = (spectrum(&grid), sums(&grid));
    p.total.store(lens.len() as u64 + 6, std::sync::atomic::Ordering::Relaxed);
    let mut best: Vec<(f64, f64, f64)> = lens
        .par_iter()
        .flat_map_iter(|&l| {
            let mut out = vec![];
            if !p.cancelled() {
                let v = bins(&bt, &by, t0, t1, l);
                let sb = sums(&v);
                let mut c: Vec<Complex64> = ga.iter().zip(spectrum(&v)).map(|(a, b)| a * b.conj()).collect();
                inv.process(&mut c);
                let mut top = (f64::MIN, 0i64);
                for lag in 1 - l as i64..n as i64 {
                    let (i, j) = (lag.max(0) as usize, (n as i64).min(lag + l as i64) as usize);
                    let (m, off) = ((j - i) as f64, (i as i64 - lag) as usize);
                    let covered = m / l.min(n) as f64;
                    // Bei freier Abtastrate muss fast die ganze Quelle liegen, sonst ließe sich alles zurechtstrecken.
                    let enough = if step.is_some() { covered >= 0.5 } else { m >= 0.8 * l as f64 && m >= 0.2 * n as f64 };
                    if m < 8.0 || !enough {
                        continue;
                    }
                    let part = |s: &[[f64; 2]], i: usize, j: usize| [s[j][0] - s[i][0], s[j][1] - s[i][1]];
                    let (a, b) = (part(&sa, i, j), part(&sb, off, off + (j - i)));
                    let (va, vb) = (a[1] - a[0] * a[0] / m, b[1] - b[0] * b[0] / m);
                    if va <= 1e-9 * sa[n][1] || vb <= 1e-9 * sb[l][1] {
                        continue;
                    }
                    let ab = c[lag.rem_euclid(size as i64) as usize].re / size as f64 - a[0] * b[0] / m;
                    let s = score(ab / (va * vb).sqrt(), covered.min(m / l as f64));
                    if s > top.0 {
                        top = (s, lag);
                    }
                }
                if top.0 > f64::MIN {
                    out.push((top.0, x0 + top.1 as f64 * dx, step.unwrap_or(l as f64 * dx / short)));
                }
            }
            p.add(1);
            out
        })
        .collect();
    if p.cancelled() {
        return Err("Abgebrochen.".into());
    }
    best.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut starts: Vec<(f64, f64, f64)> = vec![];
    for b in best {
        if starts.len() < 6 && !starts.iter().any(|s| (s.2 / b.2 - 1.0).abs() < 0.03 && (s.1 - b.1).abs() < 0.03 * long) {
            starts.push(b);
        }
    }

    // Fein: Mitte und Länge der Quelle wandern in immer kleineren Schritten.
    let fine = ax.len().clamp(2048, 16_384);
    let fa = bins(&ax, &ay, x0, x1, fine);
    let m = by.len().clamp(512, 4096);
    let fb = bins(&bt, &by, t0, t1, m);
    let (wa, wb) = (long / fine as f64, short / m as f64);
    let rate = |mid: f64, step: f64| {
        let mut s = [0.0; 6];
        for (k, b) in fb.iter().enumerate() {
            let u = (mid + step * ((k as f64 + 0.5) * wb - short / 2.0) - x0) / wa - 0.5;
            if u >= 0.0 && u < (fine - 1) as f64 {
                let (i, f) = (u as usize, u.fract());
                let a = fa[i] + (fa[i + 1] - fa[i]) * f;
                for (s, v) in s.iter_mut().zip([1.0, a, *b, a * a, b * b, a * b]) {
                    *s += v;
                }
            }
        }
        let n = s[0];
        let (va, vb) = (s[3] - s[1] * s[1] / n, s[4] - s[2] * s[2] / n);
        if n < 8.0 || !(va > 0.0 && vb > 0.0) {
            return (f64::MIN, 0.0);
        }
        (((s[5] - s[1] * s[2] / n) / (va * vb).sqrt()).abs(), n / m as f64)
    };
    let refined = starts.par_iter().map(|&(_, start, st)| {
        let (mut at, mut log) = (start + st * short / 2.0, st.ln());
        let (mut top, covered) = rate(at, log.exp());
        let (mut da, mut dl) = (2.0 * dx, if step.is_some() { 0.0 } else { 0.01 });
        // Hier zählt nur noch die Korrelation; die Deckung zöge die Quelle sonst ein wenig zur Mitte.
        let judge = |at: f64, log: f64| Some(rate(at, log.exp())).filter(|r| r.1 >= 0.9 * covered).map_or(f64::MIN, |r| r.0);
        while da > 1e-8 * long && !p.cancelled() {
            let tries = [(da, 0.0), (-da, 0.0), (0.0, dl), (0.0, -dl), (da, dl), (da, -dl), (-da, dl), (-da, -dl)];
            let next = tries.iter().map(|t| (judge(at + t.0, log + t.1), at + t.0, log + t.1)).max_by(|a, b| a.0.total_cmp(&b.0)).unwrap();
            if next.0 > top + 1e-12 {
                (top, at, log) = next;
            } else {
                (da, dl) = (da / 2.0, dl / 2.0);
            }
        }
        p.add(1);
        let st = step.unwrap_or(log.exp());
        (score(top, rate(at, st).1), Map { start: at - st * (short / 2.0 + t0), step: st })
    });
    let best = refined.max_by(|a, b| a.0.total_cmp(&b.0)).filter(|b| b.0 > -1.0);
    let map = best.map(|b| b.1).ok_or("Die Signale überlappen sich zu wenig.")?;
    Ok(sharpen((&ax, &ay), (&bt, &by), map, step.is_none(), p))
}

/// Integral eines Signals, zwischen den Stützstellen linear abgelesen
struct Area {
    lo: f64,
    w: f64,
    sum: Vec<f64>,
}

impl Area {
    fn new(t: &[f64], y: &[f64], n: usize) -> Self {
        let (lo, hi) = (t[0], t[t.len() - 1]);
        let w = (hi - lo) / n as f64;
        let mut s = 0.0;
        let steps = bins(t, y, lo, hi, n).into_iter().map(|v| {
            s += v * w;
            s
        });
        Self { lo, w, sum: std::iter::once(0.0).chain(steps).collect() }
    }

    /// Wie stark sich der Verlauf um `t` ändert, verglichen mit der Strecke `h` davor und danach. Ein
    /// gleichmäßiger Anstieg ergibt 0, ein Sprung oder Knick einen Ausschlag. `None` am Rand.
    fn change(&self, t: f64, h: f64) -> Option<f64> {
        let at = |t: f64| {
            let u = (t - self.lo) / self.w;
            let i = u as usize;
            (u >= 0.0 && i + 1 < self.sum.len()).then(|| self.sum[i] + (self.sum[i + 1] - self.sum[i]) * (u - i as f64))
        };
        let (far, near, mid) = (at(t + 2.0 * h)? + at(t - 2.0 * h)?, at(t + h)? + at(t - h)?, at(t)?);
        Some((4.0 * near - far - 6.0 * mid) / h)
    }
}

/// Richtet an Sprüngen und Knicken aus. Die Korrelation der Werte allein zieht die Zeit schief, sobald
/// die Signale nicht streng proportional sind, etwa durch Hysterese. Der Zeitpunkt einer Änderung bleibt davon unberührt.
fn sharpen(a: (&[f64], &[f64]), b: (&[f64], &[f64]), map: Map, free: bool, p: &Progress) -> Map {
    let (t0, t1) = (b.0[0], b.0[b.0.len() - 1]);
    let (short, mid) = (t1 - t0, (t0 + t1) / 2.0);
    let (fa, fb) = (Area::new(a.0, a.1, a.0.len().clamp(64, 65_536)), Area::new(b.0, b.1, b.0.len().clamp(64, 65_536)));
    // Betrag der Korrelation der Änderungen über die Strecke `h` (in der Zeit des Ziels)
    let rate = |at: f64, step: f64, h: f64| {
        let points = (12.0 * short * step / h).clamp(1000.0, 8000.0) as usize;
        let (mut n, mut s) = (0.0, [0.0; 3]);
        for k in 0..points {
            let t = t0 + short * (k as f64 + 0.5) / points as f64;
            if let (Some(a), Some(b)) = (fa.change(at + step * (t - mid), h), fb.change(t, h / step)) {
                n += 1.0;
                s = [s[0] + a * a, s[1] + b * b, s[2] + a * b];
            }
        }
        if n < 0.5 * points as f64 || s[0] <= 0.0 || s[1] <= 0.0 { 0.0 } else { (s[2] / (s[0] * s[1]).sqrt()).abs() }
    };
    let (at, step) = (map.start + map.step * mid, map.step);
    let long = short * step;
    // Im Groben darf sich die Lage um ein Zehntel ändern, danach nur noch um die jeweils betrachtete Strecke.
    let wide = long / 100.0;
    let k = if free { 24 } else { 0 };
    let tries: Vec<(f64, f64)> = (-30..=30).flat_map(|i| (-k..=k).map(move |j| (f64::from(i) / 3.0, f64::from(j) * 0.005))).collect();
    let mut found: Vec<(f64, f64, f64)> = tries.par_iter().map(|(i, j)| (rate(at + i * wide, step * j.exp(), wide), at + i * wide, step * j.exp())).collect();
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    // Der höchste Wert im Groben muss nicht der richtige sein. Mehrere Lagen werden zu Ende verfolgt.
    let mut starts: Vec<(f64, f64, f64)> = vec![];
    for f in found.into_iter().filter(|f| f.0 > 0.4) {
        if starts.len() < 16 && !starts.iter().any(|s| (s.1 - f.1).abs() < 0.7 * wide && (s.2 / f.2).ln().abs() < 0.012) {
            starts.push(f);
        }
    }
    let follow = |&(_, at, step): &(f64, f64, f64)| {
        let (mut at, mut step, mut h, mut before) = (at, step, wide, 0.0);
        while h > long / 2000.0 && !p.cancelled() {
            let (mut top, mut x, mut s) = (rate(at, step, h), at, step);
            let (mut da, mut dl) = (h / 2.0, if free { h / long } else { 0.0 });
            while da > 1e-3 * h {
                let tries = [(da, 0.0), (-da, 0.0), (0.0, dl), (0.0, -dl), (da, dl), (da, -dl), (-da, dl), (-da, -dl)];
                let next = tries.iter().map(|t| (rate(x + t.0, s * t.1.exp(), h), x + t.0, s * t.1.exp())).max_by(|a, b| a.0.total_cmp(&b.0));
                match next.filter(|n| n.0 > top + 1e-9) {
                    Some(n) => (top, x, s) = n,
                    None => (da, dl) = (da / 2.0, dl / 2.0),
                }
            }
            // Wird es beim Verfeinern nur noch Rauschen, gilt die letzte brauchbare Stufe.
            if top < 0.4 || top < before - 0.15 {
                break;
            }
            (at, step, before) = (x, s, top);
            h /= 2.0;
        }
        (at, step)
    };
    let judge = |at: f64, step: f64| [100.0, 200.0, 400.0].iter().map(|k| rate(at, step, long / k)).sum::<f64>() / 3.0;
    let ends = starts.par_iter().map(follow).map(|(at, step)| (judge(at, step), at, step));
    let Some((top, x, s)) = ends.max_by(|a, b| a.0.total_cmp(&b.0)) else { return map };
    // Folgen die Änderungen den Werten ohnehin, sind die Werte selbst genauer, denn sie rauschen weniger.
    if top < 0.5 || top < judge(at, step) + 0.05 {
        return map;
    }
    let new = Map { start: x - s * mid, step: s };
    let fits = |m: Map| compare(a, b, m).map_or(0.0, |c| c.r.abs());
    if fits(new) >= fits(map) - 0.03 { new } else { map }
}

/// Vergleicht die Signale bei einer gegebenen Zuordnung.
pub fn compare(a: (&[f64], &[f64]), b: (&[f64], &[f64]), map: Map) -> Option<Match> {
    let (ax, ay) = rising(a.0, a.1)?;
    let (lo, hi) = (ax[0], ax[ax.len() - 1]);
    let (mut n, mut all) = (0.0, 0.0);
    let (mut ma, mut mb, mut aa, mut bb, mut ab) = (0.0, 0.0, 0.0, 0.0, 0.0);
    let skip = (b.0.len() / 200_000).max(1);
    for (t, b) in b.0.iter().zip(b.1).step_by(skip).filter(|(t, b)| t.is_finite() && b.is_finite()) {
        all += 1.0;
        let x = map.start + map.step * t;
        if x < lo || x > hi {
            continue;
        }
        let a = linear(&ax, &ay, x);
        n += 1.0;
        let (da, db) = (a - ma, b - mb);
        (ma, mb) = (ma + da / n, mb + db / n);
        (aa, bb, ab) = (aa + da * (a - ma), bb + db * (b - mb), ab + da * (b - mb));
    }
    let factor = ab / bb;
    (n >= 3.0 && aa > 0.0 && bb > 0.0).then(|| Match { r: ab / (aa * bb).sqrt(), factor, offset: ma - factor * mb, inside: n / all })
}

/// Werte der Quelle zu den Zeiten `x` des Ziels. Fehlende Werte der Quelle werden überbrückt.
pub fn resample(x: &[f64], source: (&[f64], &[f64]), map: Map, between: Between, beyond: Beyond) -> Result<Vec<f64>, String> {
    // Eine rückwärts laufende oder stehende Zeit hat keinen Sinn.
    if !(map.step > 0.0 && map.start.is_finite() && map.step.is_finite()) {
        return Err("Die Abtastrate muss größer als null sein.".into());
    }
    if source.1.iter().all(|v| !v.is_finite()) {
        return Ok(vec![f64::NAN; x.len()]);
    }
    let (t, y) = rising(source.0, source.1).ok_or("Die Zeit der Quelldatei steigt nicht durchgehend.")?;
    let n = t.len();
    let at = |x: f64| (x - map.start) / map.step;
    let slopes = if between == Between::Smooth { slopes(&t, &y) } else { vec![] };
    // Abzug des Mittelwerts: Sonst verlören große Werte in den Summen Stellen.
    let mean = y.iter().sum::<f64>() / n as f64;
    let total = if between == Between::Mean { sums(&y.iter().map(|v| v - mean).collect::<Vec<_>>()) } else { vec![] };
    // Randverlauf aus den äußersten Werten, damit Rauschen ihn nicht bestimmt
    let k = (n / 50).clamp(2, 50).min(n);
    let (first, last) = (line(&t[..k], &y[..k]), line(&t[n - k..], &y[n - k..]));
    // Ein Rest aus dem Umrechnen darf den ersten und letzten Wert nicht verlieren.
    let slack = 1e-9 * (t[n - 1] - t[0]);
    let value = |i: usize| {
        let u = at(x[i]);
        if !u.is_finite() {
            return f64::NAN;
        }
        if u < t[0] - slack || u > t[n - 1] + slack {
            let (edge, l, v) = if u < t[0] { (t[0], first, y[0]) } else { (t[n - 1], last, y[n - 1]) };
            return match beyond {
                Beyond::Empty => f64::NAN,
                Beyond::Hold => v,
                Beyond::Line => v + l * (u - edge),
            };
        }
        let k = t.partition_point(|t| *t <= u).clamp(1, n - 1);
        let (w, f) = (t[k] - t[k - 1], ((u - t[k - 1]) / (t[k] - t[k - 1])).clamp(0.0, 1.0));
        let straight = y[k - 1] + (y[k] - y[k - 1]) * f;
        match between {
            Between::Linear => straight,
            Between::Nearest => y[if f < 0.5 { k - 1 } else { k }],
            Between::Smooth => {
                let (a, b) = (slopes[k - 1] * w, slopes[k] * w);
                let (f2, f3) = (f * f, f * f * f);
                (2.0 * f3 - 3.0 * f2 + 1.0) * y[k - 1] + (f3 - 2.0 * f2 + f) * a + (3.0 * f2 - 2.0 * f3) * y[k] + (f3 - f2) * b
            }
            Between::Mean => {
                // Bis zur halben Strecke zum Nachbarn auf jeder Seite
                let near = |j: Option<&f64>| j.map(|x| at(*x)).filter(|v| v.is_finite()).map(|v| (v - u).abs() / 2.0);
                let (l, r) = (near(i.checked_sub(1).and_then(|j| x.get(j))), near(x.get(i + 1)));
                let (l, r) = (l.or(r).unwrap_or(0.0), r.or(l).unwrap_or(0.0));
                let (a, b) = (t.partition_point(|t| *t < u - l), t.partition_point(|t| *t < u + r));
                if b < a + 2 { straight } else { mean + (total[b][0] - total[a][0]) / (b - a) as f64 }
            }
        }
    };
    Ok((0..x.len()).into_par_iter().map(value).collect())
}

/// Steigung der Ausgleichsgeraden
fn line(t: &[f64], y: &[f64]) -> f64 {
    let n = t.len() as f64;
    let (mt, my) = (t.iter().sum::<f64>() / n, y.iter().sum::<f64>() / n);
    let (tt, ty) = t.iter().zip(y).fold((0.0, 0.0), |s, (t, y)| (s.0 + (t - mt).powi(2), s.1 + (t - mt) * (y - my)));
    if tt > 0.0 { ty / tt } else { 0.0 }
}

/// Steigungen nach Fritsch und Carlson: Zwischen zwei Punkten bleibt die Kurve zwischen deren Werten.
fn slopes(t: &[f64], y: &[f64]) -> Vec<f64> {
    let n = t.len();
    let h: Vec<f64> = t.windows(2).map(|w| w[1] - w[0]).collect();
    let d: Vec<f64> = y.windows(2).zip(&h).map(|(w, h)| (w[1] - w[0]) / h).collect();
    (0..n)
        .map(|i| {
            if i == 0 || i == n - 1 {
                return d[if i == 0 { 0 } else { n - 2 }];
            }
            let (a, b) = (d[i - 1], d[i]);
            if a * b <= 0.0 {
                return 0.0;
            }
            let (p, q) = (2.0 * h[i] + h[i - 1], h[i] + 2.0 * h[i - 1]);
            (p + q) / (p / a + q / b)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Belasten, Halten und Entlasten mit ungleichen Flanken
    fn load(t: f64) -> f64 {
        let up = ((t - 10.0) / 60.0).clamp(0.0, 1.0).powf(1.4);
        up - ((t - 80.0) / 45.0).clamp(0.0, 1.0).powf(0.8) + 0.02 * (t * 0.9).sin() * up
    }

    fn noise(i: usize) -> f64 {
        ((i as f64 * 12.9898).sin() * 43758.5453).rem_euclid(1.0) - 0.5
    }

    #[test]
    fn beginn_und_abtastrate_finden() {
        // Ziel mit 1000 Hz in ms, Quelle mit 203,05 Hz ohne Zeit, 7,3 s später gestartet
        let x: Vec<f64> = (0..166_000).map(|i| i as f64).collect();
        let a: Vec<f64> = x.iter().enumerate().map(|(i, x)| -2e6 + 1.7e6 * load(x / 1000.0) + 4e3 * noise(i)).collect();
        let t: Vec<f64> = (0..29_000).map(f64::from).collect();
        for sign in [1.0, -1.0] {
            let b: Vec<f64> = t.iter().enumerate().map(|(i, t)| sign * 400.0 * load(t / 203.05 + 7.3) + 0.5 * noise(i + 7)).collect();
            let m = align((&x, &a), (&t, &b), None, &Progress::default()).unwrap();
            assert!((1000.0 / m.step - 203.05).abs() < 0.1 && (m.start - 7300.0).abs() < 30.0, "{m:?}");
            let c = compare((&x, &a), (&t, &b), m).unwrap();
            assert!(c.r * sign > 0.999 && (c.factor * sign / 4250.0 - 1.0).abs() < 0.01 && c.inside > 0.99, "{c:?}");
            // Mit bekannter Abtastrate bleibt sie unangetastet. Die Quelle darf früher beginnen.
            let late: Vec<f64> = (40_000..166_000).map(f64::from).collect();
            let m = align((&late, &a[40_000..]), (&t, &b), Some(1000.0 / 203.05), &Progress::default()).unwrap();
            assert!(m.step == 1000.0 / 203.05 && (m.start - 7300.0).abs() < 30.0, "{m:?}");
        }
        let flat = vec![3.0; t.len()];
        assert!(align((&x, &a), (&t, &flat), None, &Progress::default()).is_err());
    }

    /// Dehnung mit Hysterese: Die Werte allein legen eine falsche Abtastrate nahe, Sprünge und Knicke nicht.
    #[test]
    fn knicke_schlagen_werte() {
        let force = |t: f64| {
            let up = ((t - 10.0) / 70.0).clamp(0.0, 1.0).powf(1.5);
            if t < 5.0 || t > 157.0 { 0.0 } else { 4.0 + 400.0 * (up - ((t - 85.0) / 65.0).clamp(0.0, 1.0).powf(0.7)) }
        };
        let x: Vec<f64> = (0..166_000).map(|i| i as f64 / 1000.0).collect();
        let a: Vec<f64> = x.iter().map(|t| force(*t).powf(0.9) + if *t > 85.0 { 0.06 * force(*t) * (1.0 - force(*t) / 404.0) } else { 0.0 }).collect();
        let t: Vec<f64> = (0..31_000).map(f64::from).collect();
        let b: Vec<f64> = t.iter().map(|t| force(t / 198.5 + 2.95)).collect();
        let m = align((&x, &a), (&t, &b), None, &Progress::default()).unwrap();
        assert!((1.0 / m.step - 198.5).abs() < 0.3 && (m.start - 2.95).abs() < 0.1, "{m:?} {}", 1.0 / m.step);
    }

    #[test]
    fn zwischen_und_ausserhalb() {
        let t = [0.0, 1.0, 2.0, 3.0, 4.0];
        let y = [0.0, 10.0, f64::NAN, 30.0, 30.0];
        let map = Map { start: 100.0, step: 2.0 };
        let x = [98.0, 100.0, 101.0, 104.0, 107.0, 108.0, 110.0];
        let go = |b, e| resample(&x, (&t, &y), map, b, e).unwrap();
        let v = go(Between::Linear, Beyond::Empty);
        assert!(v[0].is_nan() && v[6].is_nan());
        assert_eq!(v[1..6], [0.0, 5.0, 20.0, 30.0, 30.0]);
        let v = go(Between::Nearest, Beyond::Hold);
        assert_eq!(v, [0.0, 0.0, 10.0, 30.0, 30.0, 30.0, 30.0]);
        let v = go(Between::Linear, Beyond::Line);
        assert_eq!((v[0], v[6]), (-10.0, 30.0));
        let v = go(Between::Smooth, Beyond::Empty);
        assert!(v[1] == 0.0 && v[5] == 30.0 && v[2] > 0.0 && v[2] < 10.0 && v[4] <= 30.0, "{v:?}");
        assert!(resample(&x, (&t, &y), Map { start: 0.0, step: 0.0 }, Between::Linear, Beyond::Empty).is_err());
        // Eine schnelle Quelle: Mitteln unterdrückt, was zwischen den Zielwerten schwankt.
        let t: Vec<f64> = (0..10_000).map(f64::from).collect();
        let y: Vec<f64> = t.iter().map(|t| 1e6 + t + if t % 2.0 == 0.0 { 50.0 } else { -50.0 }).collect();
        let x: Vec<f64> = (1..99).map(|i| f64::from(i) * 100.0).collect();
        let one = Map { start: 0.0, step: 1.0 };
        let v = resample(&x, (&t, &y), one, Between::Mean, Beyond::Empty).unwrap();
        assert!(v.iter().zip(&x).all(|(v, x)| (v - 1e6 - x).abs() < 1.0), "{:?}", &v[..3]);
        assert!(rising(&[0.0, 5.0, 1.0, 6.0, 2.0], &[1.0; 5]).is_none());
    }
}
