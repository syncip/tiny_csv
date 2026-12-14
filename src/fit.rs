//! Best-Fit: legt eine Kurve so auf eine andere, dass die Abweichung am kleinsten wird.

use crate::core::job::Progress;
use crate::dsp::align_x;

/// Was angepasst werden darf
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Options {
    pub x: bool,
    pub y: bool,
    /// Höhe mit einem Faktor strecken
    pub scale: bool,
    /// Lineare Drift ausgleichen
    pub tilt: bool,
    /// Einzelne Ausreißer verlieren ihr Gewicht
    pub robust: bool,
    /// Über die ganze Länge suchen statt nur um die jetzige Lage
    pub wide: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { x: true, y: true, scale: false, tilt: false, robust: true, wide: true }
    }
}

/// Ergebnis: `a(x + dx) ≈ factor · b(x) + dy + tilt · (x − x0)`, `x0` ist das erste X von `b`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Fit {
    pub dx: f64,
    pub dy: f64,
    pub factor: f64,
    pub tilt: f64,
    /// Mittlere quadratische Abweichung vorher (falls sich die Kurven überlappten) und nachher
    pub before: Option<f64>,
    pub after: f64,
    /// Korrelation der aufeinandergelegten Kurven
    pub r: f64,
    /// Verglichene Punkte
    pub n: usize,
    /// Die Kurven ähneln sich zu wenig für einen Faktor; er blieb bei 1.
    pub weak: bool,
    /// X springt zurück; verglichen wurde nur ein Durchlauf.
    pub cut: bool,
}

/// Bezugspunkt der Neigung
pub fn origin(x: &[f64]) -> f64 {
    x.iter().copied().find(|v| v.is_finite()).unwrap_or(0.0)
}

/// Bei Messungen über einem Weg springt X am Ende oft an den Anfang zurück, oder davor stehen Nullen.
/// Liefert das Stück mit dem längsten durchgehend steigenden X; `near` ist der Bereich, auf den es ankommt.
fn pass(x: &[f64], y: &[f64], near: Option<(f64, f64)>) -> Option<(Vec<f64>, Vec<f64>)> {
    const LEAST: usize = 10;
    let span = x.iter().copied().fold(f64::NEG_INFINITY, f64::max) - x.iter().copied().fold(f64::INFINITY, f64::min);
    let mut steps: Vec<f64> = x.windows(2).map(|w| (w[1] - w[0]).abs()).filter(|d| *d > 0.0).collect();
    if steps.len() < LEAST - 1 {
        return None;
    }
    let mid = steps.len() / 2;
    // Zittern im Stillstand trennt nicht, ein Sprung nach vorn schon.
    let (slack, jump) = (span * 0.01, (*steps.select_nth_unstable_by(mid, f64::total_cmp).1 * 20.0).max(span * 0.1));
    let best = |sign: f64, near: (f64, f64)| -> Option<(f64, Vec<usize>)> {
        let mut runs: Vec<Vec<usize>> = vec![vec![]];
        let mut top = f64::NAN;
        for (i, v) in x.iter().map(|v| v * sign).enumerate() {
            if v < top - slack || v > top + jump {
                runs.push(vec![]);
                top = f64::NAN;
            }
            if top.is_nan() || v >= top {
                runs.last_mut().unwrap().push(i);
                top = v;
            }
        }
        let length = |r: &[usize]| {
            let (a, b) = (x[r[0]], x[r[r.len() - 1]]);
            (a.max(b).min(near.1) - a.min(b).max(near.0)).max(0.0)
        };
        let runs: Vec<(f64, Vec<usize>)> = runs.into_iter().filter(|r| r.len() >= LEAST).map(|r| (length(&r), r)).filter(|r| r.0 > 0.0).collect();
        let most = runs.iter().map(|r| r.0).fold(0.0, f64::max);
        // Unter fast gleich langen zählt der mit den meisten Werten.
        runs.into_iter().filter(|r| r.0 >= most * 0.9).max_by_key(|r| r.1.len())
    };
    let all = (f64::NEG_INFINITY, f64::INFINITY);
    [near.unwrap_or(all), all].into_iter().find_map(|near| {
        let (up, down) = (best(1.0, near), best(-1.0, near));
        let back = down.as_ref().is_some_and(|d| up.as_ref().is_none_or(|u| u.0 < d.0 * 0.5));
        let mut run = if back { down } else { up }?.1;
        if back {
            run.reverse();
        }
        Some(run.into_iter().map(|i| (x[i], y[i])).unzip())
    })
}

const NO_PASS: &str = "In einer der Kurven gibt es kein Stück mit mindestens zehn Werten, in dem X durchgehend steigt. \
    Ohne so ein Stück lassen sich Verläufe nicht vergleichen. Nimm als X-Achse eine Spalte, die steigt, etwa die Zeit oder die Zeilennummer.";

struct Pair {
    ax: Vec<f64>,
    ay: Vec<f64>,
    bx: Vec<f64>,
    by: Vec<f64>,
    x0: f64,
    /// Rauschen von `a` als Varianz
    noise: f64,
    window: (f64, f64),
    /// Um diesen Abstand von `x0` dreht die Neigung, wenn die Höhe fest ist.
    pivot: f64,
    /// Mindestzahl gemeinsamer Punkte je Punkt von `b`
    share: f64,
}

/// Punkte von `b` mit dem Wert von `a` an derselben Stelle
#[derive(Default)]
struct Common {
    x: Vec<f64>,
    b: Vec<f64>,
    a: Vec<f64>,
    /// Um so viel dämpft das Interpolieren das Rauschen; ohne Ausgleich lägen halbe Schritte scheinbar besser.
    damp: f64,
    pivot: f64,
}

/// Festgehaltene Höhe: Bei diesem X von `b` liegt die Null der Kurve auf dieser Höhe im Diagramm.
pub type Hold = Option<(f64, f64)>;

type Line = [f64; 3];

impl Pair {
    fn common(&self, dx: f64, most: usize) -> Common {
        let (lo, hi) = (self.window.0.max(self.ax[0]), self.window.1.min(self.ax[self.ax.len() - 1]));
        let sorted = self.bx.windows(2).all(|w| w[0] <= w[1]);
        let range = if sorted { self.bx.partition_point(|x| x + dx < lo)..self.bx.partition_point(|x| x + dx <= hi) } else { 0..self.bx.len() };
        let step = (range.len() / most).max(1);
        let mut c = Common { pivot: self.pivot, ..Default::default() };
        for i in range.step_by(step) {
            let at = self.bx[i] + dx;
            if !(at >= lo && at <= hi) {
                continue;
            }
            let k = self.ax.partition_point(|v| *v < at).clamp(1, self.ax.len() - 1);
            let (p, q) = (self.ax[k - 1], self.ax[k]);
            let t = if q > p { ((at - p) / (q - p)).clamp(0.0, 1.0) } else { 0.0 };
            c.x.push(self.bx[i] - self.x0);
            c.b.push(self.by[i]);
            c.a.push(self.ay[k - 1] + (self.ay[k] - self.ay[k - 1]) * t);
            c.damp += 2.0 * t * (1.0 - t);
        }
        c.damp *= self.noise / c.x.len().max(1) as f64;
        let need = (self.bx.len().div_ceil(step) as f64 * self.share).min(self.bx.len() as f64);
        if c.x.len() < 3 || (c.x.len() as f64) < need { Common::default() } else { c }
    }

    fn cost(&self, dx: f64, o: &Options, dy: f64, most: usize) -> f64 {
        let c = self.common(dx, most);
        if c.x.is_empty() {
            return f64::INFINITY;
        }
        let l = c.solve(o, dy);
        let mut r: Vec<f64> = c.rest(&l).map(|r| r * r).collect();
        // Robust zählt nur das beste Fünftel nicht mit: die größten 20 % der Abweichungen.
        let n = if o.robust { (r.len() * 4).div_ceil(5) } else { r.len() };
        if n < r.len() {
            r.select_nth_unstable_by(n, f64::total_cmp);
        }
        r[..n].iter().sum::<f64>() / n as f64 + c.damp
    }

    /// Bestes `dx` im Bereich `mid ± half`: erst ein Raster, dann goldener Schnitt.
    fn search(&self, mid: f64, half: f64, o: &Options, dy: f64) -> (f64, f64) {
        const N: i32 = 60;
        let step = half / N as f64;
        let cost = |dx: f64, most: usize| self.cost(dx, o, dy, most);
        let best = (-N..=N).map(|k| mid + k as f64 * step).map(|dx| (cost(dx, 3000), dx)).min_by(|a, b| a.0.total_cmp(&b.0)).unwrap();
        if !best.0.is_finite() || step <= 0.0 {
            return (cost(mid, 20_000), mid);
        }
        let g = (5f64.sqrt() - 1.0) / 2.0;
        let (mut a, mut b) = (best.1 - step, best.1 + step);
        let (mut p, mut q) = (b - g * (b - a), a + g * (b - a));
        let (mut fp, mut fq) = (cost(p, 20_000), cost(q, 20_000));
        for _ in 0..40 {
            if fp < fq {
                (b, q, fq) = (q, p, fp);
                p = b - g * (b - a);
                fp = cost(p, 20_000);
            } else {
                (a, p, fp) = (p, q, fq);
                q = a + g * (b - a);
                fq = cost(q, 20_000);
            }
        }
        // Die unveränderte Lage gewinnt bei Gleichstand.
        [(cost(mid, 20_000) * (1.0 - 1e-9), mid), (cost(best.1, 20_000), best.1), (fp, p), (fq, q)]
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap()
    }
}

impl Common {
    fn rest<'a>(&'a self, l: &'a Line) -> impl Iterator<Item = f64> + 'a {
        (0..self.x.len()).map(|i| self.a[i] - l[0] * self.b[i] - l[1] - l[2] * self.x[i])
    }

    /// Faktor, Höhe und Neigung nach kleinsten Quadraten; was nicht frei ist, bleibt bei 1, `dy` und 0.
    fn solve(&self, o: &Options, dy: f64) -> Line {
        let n = self.x.len();
        let mut w = vec![1.0; n];
        let mut l = self.weighted(o, dy, &w);
        if o.robust && (o.y || o.scale || o.tilt) {
            for _ in 0..12 {
                let r: Vec<f64> = self.rest(&l).map(f64::abs).collect();
                let mut m = r.clone();
                let mid = *m.select_nth_unstable_by(n / 2, f64::total_cmp).1 * 1.4826;
                if mid <= 0.0 {
                    break;
                }
                // Tukeys Gewicht: Werte jenseits von 4,7 Streuungen fallen ganz heraus.
                w.iter_mut().zip(&r).for_each(|(w, r)| *w = (1.0 - (r / (4.685 * mid)).powi(2)).max(0.0).powi(2));
                let next = self.weighted(o, dy, &w);
                let done = (0..3).all(|k| (next[k] - l[k]).abs() <= 1e-10 * l[k].abs());
                l = next;
                if done {
                    break;
                }
            }
        }
        l
    }

    fn weighted(&self, o: &Options, dy: f64, w: &[f64]) -> Line {
        let sum: f64 = w.iter().sum::<f64>().max(1e-300);
        let mean = |v: &dyn Fn(usize) -> f64| (0..w.len()).map(|i| w[i] * v(i)).sum::<f64>() / sum;
        // Ohne freie Höhe geht die Gerade am Drehpunkt durch den festen Versatz statt durch den Schwerpunkt.
        let (mb, mx, ma) = if o.y { (mean(&|i| self.b[i]), mean(&|i| self.x[i]), mean(&|i| self.a[i])) } else { (0.0, self.pivot, dy) };
        let (b, x, a) = (|i: usize| self.b[i] - mb, |i: usize| self.x[i] - mx, |i: usize| self.a[i] - ma);
        let (bb, xx, bx) = (mean(&|i| b(i) * b(i)), mean(&|i| x(i) * x(i)), mean(&|i| b(i) * x(i)));
        let (ab, ax) = (mean(&|i| a(i) * b(i)), mean(&|i| a(i) * x(i)));
        let (mut f, mut m) = (1.0, 0.0);
        let det = bb * xx - bx * bx;
        if o.scale && o.tilt && det > 1e-12 * bb * xx {
            (f, m) = ((ab * xx - ax * bx) / det, (ax * bb - ab * bx) / det);
        } else if o.scale && !o.tilt && bb > 0.0 {
            f = ab / bb;
        } else if o.tilt && xx > 0.0 {
            m = (ax - bx) / xx;
        }
        [f, ma - f * mb - m * mx, m]
    }
}

fn rms(r: impl Iterator<Item = f64>) -> f64 {
    let (s, n) = r.fold((0.0, 0), |(s, n), v| (s + v * v, n + 1));
    (s / n.max(1) as f64).sqrt()
}

fn correlation(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len() as f64;
    let (ma, mb) = (a.iter().sum::<f64>() / n, b.iter().sum::<f64>() / n);
    let (mut aa, mut bb, mut ab) = (0.0, 0.0, 0.0);
    for (a, b) in a.iter().zip(b) {
        (aa, bb, ab) = (aa + (a - ma).powi(2), bb + (b - mb).powi(2), ab + (a - ma) * (b - mb));
    }
    if aa > 0.0 && bb > 0.0 { ab / (aa * bb).sqrt() } else { 0.0 }
}

/// Legt `b` auf `a`. `start` ist die jetzige Verschiebung von `b`, `window` der X-Bereich von `a`, der zählt.
pub fn fit(a: (&[f64], &[f64]), b: (&[f64], &[f64]), start: [f64; 2], window: Option<(f64, f64)>, o: &Options) -> Result<Fit, String> {
    fit_held(a, b, start, window, o, None)
}

/// Wie `fit`, mit `hold` bleibt aber die Null von `b` auf fester Höhe: Nur X, Faktor und Neigung sind frei.
pub fn fit_held(
    a: (&[f64], &[f64]),
    b: (&[f64], &[f64]),
    start: [f64; 2],
    window: Option<(f64, f64)>,
    o: &Options,
    hold: Hold,
) -> Result<Fit, String> {
    let o = &Options { y: o.y && hold.is_none(), ..*o };
    let height = hold.map_or(start[1], |h| h.1);
    let clean = |(x, y): (&[f64], &[f64])| -> (Vec<f64>, Vec<f64>) {
        x.iter().zip(y).filter(|(x, y)| x.is_finite() && y.is_finite()).map(|(x, y)| (*x, *y)).unzip()
    };
    let ((mut ax, mut ay), (mut bx, mut by)) = (clean(a), clean(b));
    if ax.len() < 3 || bx.len() < 3 {
        return Err("Beide Kurven brauchen mindestens drei Werte.".into());
    }
    let mut cut = false;
    if !rising(&ax) {
        (ax, ay) = pass(&ax, &ay, window).ok_or(NO_PASS)?;
        cut = true;
    }
    if o.x && !rising(&bx) {
        (bx, by) = pass(&bx, &by, window.map(|w| (w.0 - start[0], w.1 - start[0]))).ok_or(NO_PASS)?;
        cut = true;
    }
    let window = window.unwrap_or((f64::NEG_INFINITY, f64::INFINITY));
    let inside = ax.partition_point(|x| *x < window.0)..ax.partition_point(|x| *x <= window.1);
    if inside.len() < 3 {
        return Err("Im sichtbaren Ausschnitt liegen zu wenige Werte der Bezugskurve.".into());
    }
    let len = |x: &[f64]| x[x.len() - 1] - x[0];
    let (la, lb) = (len(&ax[inside.clone()]), bx.iter().fold(f64::NEG_INFINITY, |m, v| m.max(*v)) - bx.iter().fold(f64::INFINITY, |m, v| m.min(*v)));
    // Mindestens 20 % der kürzeren Kurve müssen sich überlappen.
    let share = if o.x && lb > 0.0 { 0.2 * (la / lb).min(1.0) } else { 0.0 };
    let mut bend: Vec<f64> = ay.windows(3).step_by((ay.len() / 20_000).max(1)).map(|w| (w[0] - 2.0 * w[1] + w[2]).abs()).collect();
    let k = bend.len() / 2;
    let noise = (*bend.select_nth_unstable_by(k, f64::total_cmp).1 * 1.4826).powi(2) / 6.0;
    let x0 = origin(b.0);
    let p = Pair { x0, ax, ay, bx, by, noise, window, share, pivot: hold.map_or(0.0, |h| h.0 - x0) };

    let mut dx = start[0];
    if o.x {
        let short = la.min(lb);
        let mut best = p.search(start[0], short * 0.05, o, height);
        if o.wide {
            if let Some(far) = align_x(&p.ax[inside.clone()], &p.ay[inside], &p.bx, &p.by) {
                let other = p.search(far, short * 0.02, o, height);
                if other.0 < best.0 {
                    best = other;
                }
            }
        }
        if !best.0.is_finite() {
            return Err("Die Kurven überlappen sich in X zu wenig.".into());
        }
        dx = best.1;
    }
    let c = p.common(dx, 200_000);
    if c.x.is_empty() {
        return Err("Die Kurven überlappen sich in X nicht.".into());
    }
    let mut l = c.solve(o, height);
    let weak = o.scale && (!l[0].is_finite() || l[0] == 0.0 || correlation(&c.a, &c.b).abs() < 0.3);
    if weak {
        // Bei reinem Rauschen ginge der Faktor gegen null und die Kurve würde flach.
        return fit_held(a, b, start, Some(window), &Options { scale: false, ..*o }, hold).map(|f| Fit { weak: true, ..f });
    }
    if !o.y && !o.scale && !o.tilt {
        l = [1.0, height, 0.0];
    }
    let was = p.common(start[0], 200_000);
    let model: Vec<f64> = (0..c.x.len()).map(|i| l[0] * c.b[i] + l[1] + l[2] * c.x[i]).collect();
    Ok(Fit {
        dx,
        dy: l[1],
        factor: l[0],
        tilt: l[2],
        before: (!was.x.is_empty()).then(|| rms(was.rest(&[1.0, start[1], 0.0]))),
        after: rms(c.rest(&l)),
        r: correlation(&c.a, &model),
        n: c.x.len(),
        weak: false,
        cut,
    })
}

fn rising(x: &[f64]) -> bool {
    x.windows(2).all(|w| w[0] <= w[1]) && x.first() < x.last()
}

/// Mittlerer Verlauf aller Kurven, mit `median` unempfindlich gegen einzelne abweichende.
fn middle(curves: &[(Vec<f64>, Vec<f64>)], window: (f64, f64), median: bool) -> (Vec<f64>, Vec<f64>) {
    let ends = curves.iter().map(|c| (c.0[0], c.0[c.0.len() - 1]));
    let (lo, hi) = ends.fold((f64::INFINITY, f64::NEG_INFINITY), |m, e| (m.0.min(e.0), m.1.max(e.1)));
    let (lo, hi) = (lo.max(window.0), hi.min(window.1));
    let n = curves.iter().map(|c| c.0.len()).max().unwrap_or(0).clamp(2, 50_000);
    let mut vals = vec![];
    let at = |x: f64, vals: &mut Vec<f64>| {
        vals.clear();
        for (cx, cy) in curves.iter().filter(|c| c.0[0] <= x && x <= c.0[c.0.len() - 1]) {
            let k = cx.partition_point(|v| *v < x).clamp(1, cx.len() - 1);
            let (p, q) = (cx[k - 1], cx[k]);
            let t = if q > p { (x - p) / (q - p) } else { 0.0 };
            vals.push(cy[k - 1] + (cy[k] - cy[k - 1]) * t);
        }
        // Wo weniger als die Hälfte der Kurven liegt, sagt ihr Mittel nichts über alle.
        if vals.len() * 2 < curves.len().max(3) {
            return None;
        }
        if !median || vals.len() < 3 {
            return Some(vals.iter().sum::<f64>() / vals.len() as f64);
        }
        vals.sort_by(f64::total_cmp);
        let m = vals.len() / 2;
        Some(if vals.len() % 2 == 1 { vals[m] } else { (vals[m - 1] + vals[m]) / 2.0 })
    };
    (0..n).map(|i| lo + (hi - lo) * i as f64 / (n - 1) as f64).filter_map(|x| Some((x, at(x, &mut vals)?))).unzip()
}

/// Legt beliebig viele Kurven aufeinander, ohne dass eine als Bezug liegen bleibt: Alle rücken an ihren
/// gemeinsamen Verlauf. Im Mittel bleiben Lage, Höhe, Faktor und Neigung unverändert.
/// Kurven mit `zeros` (X ihrer Null) bleiben mit ihrer Null auf der Höhe 0, und die übrigen richten sich danach.
pub fn together(
    curves: &[(&[f64], &[f64])],
    start: &[[f64; 2]],
    zeros: &[Option<f64>],
    window: Option<(f64, f64)>,
    o: &Options,
    p: &Progress,
) -> Vec<Result<Fit, String>> {
    const ROUNDS: usize = 4;
    let full = |c: &(&[f64], &[f64])| rising(&c.0.iter().zip(c.1).filter(|(x, y)| x.is_finite() && y.is_finite()).map(|p| *p.0).collect::<Vec<_>>());
    if !curves.iter().all(full) {
        // Nur die steigenden Stücke vergleichen und das Ergebnis auf die ganzen Kurven übertragen.
        let piece = |(c, s): (&(&[f64], &[f64]), &[f64; 2])| {
            let (x, y): (Vec<f64>, Vec<f64>) = c.0.iter().zip(c.1).filter(|(x, y)| x.is_finite() && y.is_finite()).map(|(x, y)| (*x, *y)).unzip();
            if rising(&x) { Some((x, y)) } else { pass(&x, &y, window.map(|w| (w.0 - s[0], w.1 - s[0]))) }
        };
        let pieces: Vec<_> = curves.iter().zip(start).map(piece).collect();
        let part: Vec<(&[f64], &[f64])> = pieces.iter().flatten().map(|c| (&c.0[..], &c.1[..])).collect();
        let at: Vec<[f64; 2]> = pieces.iter().zip(start).filter(|p| p.0.is_some()).map(|p| *p.1).collect();
        let held: Vec<Option<f64>> = pieces.iter().zip(zeros).filter(|p| p.0.is_some()).map(|p| *p.1).collect();
        let mut found = together(&part, &at, &held, window, o, p).into_iter();
        let back = |(c, piece): (&(&[f64], &[f64]), &Option<(Vec<f64>, Vec<f64>)>)| {
            let Some(q) = piece else { return Some(Err(NO_PASS.to_owned())) };
            // Die Neigung dreht um das erste X; das ist beim Stück ein anderes.
            Some(found.next()?.map(|f| Fit { dy: f.dy + f.tilt * (origin(c.0) - origin(&q.0)), cut: q.0.len() < c.0.len(), ..f }))
        };
        return curves.iter().zip(&pieces).map_while(back).collect();
    }
    let win = window.unwrap_or((f64::NEG_INFINITY, f64::INFINITY));
    let still = Options { x: false, y: false, scale: false, tilt: false, robust: false, wide: false };
    let here = |s: [f64; 2]| Fit { dx: s[0], dy: s[1], factor: 1.0, tilt: 0.0, before: None, after: 0.0, r: 0.0, n: 0, weak: false, cut: false };
    let bent = |c: (&[f64], &[f64]), f: &Fit| -> Vec<f64> {
        let x0 = origin(c.0);
        c.0.iter().zip(c.1).map(|(x, y)| f.factor * y + if f.tilt == 0.0 { 0.0 } else { f.tilt * (x - x0) }).collect()
    };
    let placed = |c: (&[f64], &[f64]), f: &Fit| -> (Vec<f64>, Vec<f64>) {
        let y = bent(c, f);
        c.0.iter().zip(&y).filter(|(x, y)| x.is_finite() && y.is_finite()).map(|(x, y)| (x + f.dx, y + f.dy)).unzip()
    };
    let mut list: Vec<Item<'_>> =
        curves.iter().zip(start).zip(zeros).map(|((c, s), z)| (*c, *s, *z, Ok(here([s[0], if z.is_some() { 0.0 } else { s[1] }])))).collect();
    p.total.store((list.len() * (ROUNDS + 1)) as u64, std::sync::atomic::Ordering::Relaxed);
    // Zuerst grob auf die erste Kurve, danach mehrfach an den gemeinsamen Verlauf
    let mut target = list.first().and_then(|l| Some(placed(l.0, l.3.as_ref().ok()?))).unwrap_or_default();
    for round in 0..=ROUNDS {
        for (k, (c, _, z, f)) in list.iter_mut().enumerate() {
            if p.cancelled() {
                return vec![];
            }
            p.add(1);
            if round == 0 && k == 0 {
                continue;
            }
            if let Ok(at) = f {
                // Nach der ersten Runde liegen alle schon fast richtig.
                let o = Options { wide: o.wide && round == 0, ..*o };
                *f = fit_held((&target.0, &target.1), *c, [at.dx, at.dy], Some(win), &o, z.map(|z| (z, 0.0)));
            }
        }
        level(&mut list);
        let all: Vec<_> = list.iter().filter_map(|l| Some(placed(l.0, l.3.as_ref().ok()?))).filter(|c| c.0.len() > 2 && rising(&c.0)).collect();
        if all.len() < 2 {
            return list.into_iter().map(|l| l.3.and(Err("Es bleiben keine zwei Kurven, die sich überlappen.".into()))).collect();
        }
        target = middle(&all, win, o.robust);
        if target.0.len() < 3 {
            return list.into_iter().map(|l| l.3.and(Err("Die Kurven überlappen sich in X zu wenig.".into()))).collect();
        }
    }
    let rest = |c: (&[f64], &[f64]), at: [f64; 2]| fit((&target.0, &target.1), c, at, Some(win), &still);
    list.into_iter()
        .map(|(c, s, _, f)| {
            let f = f?;
            let now = rest((c.0, &bent(c, &f)), [f.dx, f.dy])?;
            Ok(Fit { before: rest(c, s).ok().map(|b| b.after), after: now.after, r: now.r, n: now.n, ..f })
        })
        .collect()
}

/// Kurve, Lage vorher, X ihrer Null, falls sie festgehalten wird, und Ergebnis
type Item<'a> = ((&'a [f64], &'a [f64]), [f64; 2], Option<f64>, Result<Fit, String>);

/// Nimmt heraus, was allen Kurven gemeinsam ist. Sonst wanderte der ganze Stapel oder schrumpfte auf null.
fn level(list: &mut [Item<'_>]) {
    let held = list.iter().any(|l| l.2.is_some() && l.3.is_ok());
    let zeros: Vec<Option<f64>> = list.iter().filter(|l| l.3.is_ok()).map(|l| l.2).collect();
    let mut on: Vec<(f64, [f64; 2], &mut Fit)> = list.iter_mut().filter_map(|(c, s, _, f)| Some((origin(c.0), *s, f.as_mut().ok()?))).collect();
    let n = on.len().max(1) as f64;
    let tilt = on.iter().map(|l| l.2.tilt).sum::<f64>() / n;
    let factor = (on.iter().map(|l| l.2.factor.abs().max(1e-300).ln()).sum::<f64>() / n).exp();
    let pivot = on.iter().map(|l| l.0 + l.2.dx).sum::<f64>() / n;
    for (x0, _, f) in &mut on {
        f.dy = (f.dy - tilt * (*x0 + f.dx - pivot)) / factor;
        f.tilt = (f.tilt - tilt) / factor;
        f.factor /= factor;
    }
    let dx = on.iter().map(|l| l.2.dx - l.1[0]).sum::<f64>() / n;
    // Festgehaltene Kurven geben die Höhe vor.
    let dy = if held { 0.0 } else { on.iter().map(|l| l.2.dy - l.1[1]).sum::<f64>() / n };
    on.iter_mut().for_each(|l| (l.2.dx, l.2.dy) = (l.2.dx - dx, l.2.dy - dy));
    for ((x0, _, f), z) in on.iter_mut().zip(zeros) {
        if let Some(z) = z {
            f.dy = -f.tilt * (z - *x0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(x: f64) -> f64 {
        (x * 0.7).sin() * 3.0 + (-(x - 11.0).powi(2)).exp() * 5.0 + 0.05 * x
    }
    /// Gleichverteiltes Rauschen mit fester Folge
    fn noise(seed: &mut u64) -> f64 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (*seed >> 33) as f64 / (1u64 << 31) as f64 * 2.0 - 1.0
    }
    fn near(a: f64, b: f64, e: f64) {
        assert!((a - b).abs() < e, "{a} statt {b}");
    }

    #[test]
    fn findet_lage_faktor_und_neigung() {
        let ax: Vec<f64> = (0..2000).map(|i| i as f64 * 0.01).collect();
        let ay: Vec<f64> = ax.iter().map(|x| shape(*x)).collect();
        // Andere Abtastung, um 1,234 verschoben, auf 2/3 gestaucht, versetzt und gekippt
        let bx: Vec<f64> = (0..900).map(|i| 1.0 + i as f64 * 0.017).collect();
        let by: Vec<f64> = bx.iter().map(|x| (shape(x + 1.234) - 4.0 - 0.1 * (x - 1.0)) / 1.5).collect();
        let all = Options { scale: true, tilt: true, ..Default::default() };
        for robust in [false, true] {
            for wide in [false, true] {
                let start = if wide { [0.0, 0.0] } else { [1.0, 0.0] };
                let f = fit((&ax, &ay), (&bx, &by), start, None, &Options { robust, wide, ..all }).unwrap();
                near(f.dx, 1.234, 2e-3);
                near(f.factor, 1.5, 2e-3);
                near(f.tilt, 0.1, 1e-3);
                near(f.dy, 4.0, 1e-2);
                assert!(f.after < 0.01 && f.before.unwrap() > 1.0 && f.r > 0.9999, "{f:?}");
            }
        }
        // Nur die Höhe: X, Faktor und Neigung bleiben unberührt.
        let by: Vec<f64> = bx.iter().map(|x| shape(*x) - 7.0).collect();
        let f = fit((&ax, &ay), (&bx, &by), [0.0, 0.0], None, &Options { x: false, ..Default::default() }).unwrap();
        assert_eq!((f.dx, f.factor, f.tilt), (0.0, 1.0, 0.0));
        near(f.dy, 7.0, 1e-3);
        // Nur X: die Höhe bleibt, wie sie ist.
        let by: Vec<f64> = bx.iter().map(|x| shape(x + 0.5)).collect();
        let f = fit((&ax, &ay), (&bx, &by), [0.0, 0.0], None, &Options { y: false, ..Default::default() }).unwrap();
        near(f.dx, 0.5, 2e-3);
        assert_eq!(f.dy, 0.0);
    }

    /// Abgeglichene Kurven bleiben auf ihrer Null, auch wenn eine andere Höhe besser passte.
    #[test]
    fn null_bleibt_liegen() {
        let x: Vec<f64> = (0..1500).map(|i| i as f64 * 0.013).collect();
        let a: Vec<f64> = x.iter().map(|x| shape(*x)).collect();
        let b: Vec<f64> = x.iter().map(|x| shape(x + 1.5) / 1.3 + 0.8 + 0.05 * x).collect();
        let free = fit((&x, &a), (&x, &b), [0.0; 2], None, &Options::default()).unwrap();
        assert!(free.dy.abs() > 0.3, "{free:?}");
        for (scale, tilt) in [(false, false), (true, false), (false, true), (true, true)] {
            let o = Options { scale, tilt, ..Default::default() };
            let f = fit_held((&x, &a), (&x, &b), [0.0, 9.0], None, &o, Some((6.0, 2.0))).unwrap();
            near(f.dy + f.tilt * 6.0, 2.0, 1e-9);
            assert!(f.weak || (f.factor != 1.0, f.tilt != 0.0) == (scale, tilt), "{f:?}");
            // Auch ohne Bezugskurve: Zwei sind abgeglichen, die dritte richtet ihre Höhe danach.
            let c: Vec<f64> = a.iter().map(|y| y + 7.0).collect();
            let curves: [(&[f64], &[f64]); 3] = [(&x, &a), (&x, &b), (&x, &c)];
            let zeros = [Some(3.0), Some(6.0), None];
            let r: Vec<Fit> = together(&curves, &[[0.0, 4.0]; 3], &zeros, None, &o, &Progress::default()).into_iter().map(Result::unwrap).collect();
            near(r[0].dy + r[0].tilt * 3.0, 0.0, 1e-9);
            near(r[1].dy + r[1].tilt * 6.0, 0.0, 1e-9);
            assert!(r[2].dy < -5.0, "{r:?}");
        }
        // Mit passender Null findet der Best-Fit dieselbe Lage wie ohne sie.
        let b: Vec<f64> = x.iter().map(|x| shape(x + 1.5)).collect();
        near(fit_held((&x, &a), (&x, &b), [0.0, 5.0], None, &Options::default(), Some((0.0, 0.0))).unwrap().dx, 1.5, 2e-3);
        let b: Vec<f64> = b.iter().map(|y| y / 1.3).collect();
        let f = fit_held((&x, &a), (&x, &b), [0.0, 5.0], None, &Options { scale: true, ..Default::default() }, Some((0.0, 0.0))).unwrap();
        near(f.dx, 1.5, 2e-3);
        near(f.factor, 1.3, 2e-3);
        assert_eq!(f.dy, 0.0);
    }

    #[test]
    fn ausreisser_und_rauschen() {
        let mut s = 7;
        let x: Vec<f64> = (0..400).map(|i| i as f64).collect();
        let a: Vec<f64> = x.iter().map(|x| (x / 30.0).sin() + 0.1 * noise(&mut s)).collect();
        let mut b: Vec<f64> = x.iter().map(|x| ((x + 12.0) / 30.0).sin() - 2.0 + 0.1 * noise(&mut s)).collect();
        (0..400).step_by(15).for_each(|i| b[i] = 80.0);
        let f = fit((&x, &a), (&x, &b), [0.0, 0.0], None, &Options::default()).unwrap();
        near(f.dx, 12.0, 0.6);
        near(f.dy, 2.0, 0.03);
        let plain = fit((&x, &a), (&x, &b), [0.0, 0.0], None, &Options { x: false, robust: false, ..Default::default() }).unwrap();
        assert!((plain.dy - 2.0).abs() > 1.0, "ohne Robustheit ziehen die Ausreißer: {}", plain.dy);
        // Reines Rauschen: kein Faktor, der die Kurve flach drückt, und keine halben Schritte.
        let a: Vec<f64> = x.iter().map(|_| 10.0 + noise(&mut s)).collect();
        let b: Vec<f64> = x.iter().map(|_| 8.0 + noise(&mut s)).collect();
        let f = fit((&x, &a), (&x, &b), [0.0, 0.0], None, &Options { x: false, scale: true, ..Default::default() }).unwrap();
        assert!(f.weak && f.factor == 1.0);
        near(f.dy, 2.0, 0.15);
    }

    #[test]
    fn viele_kurven_aufeinander() {
        let x: Vec<f64> = (0..1500).map(|i| i as f64 * 0.013).collect();
        // Verschiebung, Höhe und Faktor je Kurve
        let form = [(0.0, 0.0, 1.0), (1.5, 3.0, 1.2), (-0.8, -2.0, 0.8), (0.4, 10.0, 1.1), (-1.1, 4.0, 0.95)];
        let mut s = 3;
        let y: Vec<Vec<f64>> =
            form.iter().map(|(d, h, f)| x.iter().map(|x| (shape(x + d) - h) / f + 0.01 * noise(&mut s)).collect()).collect();
        let curves: Vec<(&[f64], &[f64])> = y.iter().map(|y| (&x[..], &y[..])).collect();
        for scale in [false, true] {
            let y: Vec<Vec<f64>> = form.iter().map(|(d, h, f)| x.iter().map(|x| (shape(x + d) - h) / if scale { *f } else { 1.0 }).collect()).collect();
            let curves: Vec<(&[f64], &[f64])> = y.iter().map(|y| (&x[..], &y[..])).collect();
            let o = Options { scale, ..Default::default() };
            let r: Vec<Fit> = together(&curves, &[[0.0; 2]; 5], &[None; 5], None, &o, &Progress::default()).into_iter().map(Result::unwrap).collect();
            for (f, g) in r.iter().zip(&form).skip(1) {
                near(f.dx - r[0].dx, g.0, 0.01);
                assert!(f.after < 0.05 && f.r > 0.999 && f.before.unwrap() > f.after, "{f:?}");
                if scale {
                    near(f.factor / r[0].factor, g.2, 0.01);
                } else {
                    near(f.dy - r[0].dy, g.1, 0.02);
                }
            }
            // Der Stapel als Ganzes bleibt, wo er war.
            near(r.iter().map(|f| f.dx).sum::<f64>(), 0.0, 1e-9);
            near(r.iter().map(|f| f.dy).sum::<f64>(), 0.0, 1e-9);
            near(r.iter().map(|f| f.factor).product::<f64>(), 1.0, 1e-9);
        }
        // Eine Kurve ganz woanders scheitert allein.
        let far: Vec<f64> = x.iter().map(|x| x + 1e6).collect();
        let mut more = curves.clone();
        more.push((&far, &y[0]));
        let r = together(&more, &[[0.0; 2]; 6], &[None; 6], None, &Options { x: false, ..Default::default() }, &Progress::default());
        assert!(r[5].is_err() && r[..5].iter().all(Result::is_ok), "{r:?}");
        assert!(together(&curves[..1], &[[0.0; 2]], &[None], None, &Options::default(), &Progress::default())[0].is_err());
    }

    /// Weg als X-Achse: vorn ein Block mit Nullen, dann der Hub, am Ende zurück auf null
    #[test]
    fn x_springt_zurueck() {
        let curve = |shift: f64, up: f64, back: bool| -> (Vec<f64>, Vec<f64>) {
            let mut c = (vec![0.0; 12], vec![0.0; 12]);
            let mut put = |x: f64, y: f64| (c.0.push(x), c.1.push(y));
            (0..400).for_each(|i| _ = put(73.0 + i as f64 * 0.05 - if i % 9 == 4 { 0.07 } else { 0.0 }, shape(i as f64 * 0.05 + shift) + up));
            // Der Rückweg verläuft anders und darf nicht mitzählen.
            (0..if back { 400 } else { 0 }).for_each(|i| _ = put(92.9 - i as f64 * 0.05, -30.0));
            (0..5).for_each(|_| _ = put(0.0, 0.0));
            c
        };
        let (a, b, c) = (curve(0.0, 0.0, false), curve(1.5, -4.0, false), curve(-0.8, 2.0, true));
        fn of(c: &(Vec<f64>, Vec<f64>)) -> (&[f64], &[f64]) {
            (&c.0, &c.1)
        }
        for window in [None, Some((75.0, 90.0))] {
            for (other, dx, dy) in [(&b, 1.5, 4.0), (&c, -0.8, -2.0)] {
                let f = fit(of(&a), of(other), [0.0; 2], window, &Options::default()).unwrap();
                near(f.dx, dx, 0.03);
                near(f.dy, dy, 0.1);
                assert!(f.cut && f.r > 0.99, "{f:?}");
            }
        }
        for tilt in [false, true] {
            let o = Options { tilt, ..Default::default() };
            let r: Vec<Fit> = together(&[of(&a), of(&b), of(&c)], &[[0.0; 2]; 3], &[None; 3], None, &o, &Progress::default()).into_iter().map(Result::unwrap).collect();
            near(r[1].dx - r[0].dx, 1.5, 0.05);
            near(r[2].dx - r[0].dx, -0.8, 0.05);
            let at = |f: &Fit| f.dy + f.tilt * 80.0;
            near(at(&r[1]) - at(&r[0]), 4.0, 0.2);
            assert!(r.iter().all(|f| f.cut));
        }
        // Rückwärts aufgenommen
        let (x, y): (Vec<f64>, Vec<f64>) = b.0.iter().zip(&b.1).rev().map(|(x, y)| (*x, *y)).unzip();
        near(fit(of(&a), (&x, &y), [0.0; 2], None, &Options::default()).unwrap().dx, 1.5, 0.05);
    }

    #[test]
    fn ausschnitt_und_fehler() {
        let x: Vec<f64> = (0..1000).map(|i| i as f64).collect();
        // Links passt ein Versatz von 1, rechts einer von 5.
        let a: Vec<f64> = x.iter().map(|x| (x / 20.0).sin() + if *x < 500.0 { 1.0 } else { 5.0 }).collect();
        let b: Vec<f64> = x.iter().map(|x| (x / 20.0).sin()).collect();
        let y = Options { x: false, ..Default::default() };
        near(fit((&x, &a), (&x, &b), [0.0; 2], Some((0.0, 400.0)), &y).unwrap().dy, 1.0, 1e-6);
        near(fit((&x, &a), (&x, &b), [0.0; 2], Some((600.0, 900.0)), &y).unwrap().dy, 5.0, 1e-6);
        assert!(fit((&x, &a), (&x, &b), [5000.0, 0.0], None, &y).is_err());
        let mut s = 5;
        let wild: Vec<f64> = x.iter().map(|_| noise(&mut s)).collect();
        assert!(fit((&wild, &a), (&x, &b), [0.0; 2], None, &y).unwrap_err().contains("steigt"));
        assert!(fit((&x[..2], &a[..2]), (&x, &b), [0.0; 2], None, &y).is_err());
        let gap = vec![f64::NAN; 1000];
        assert!(fit((&x, &gap), (&x, &b), [0.0; 2], None, &y).is_err());
    }
}
