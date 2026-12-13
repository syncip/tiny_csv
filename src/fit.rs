//! Best-Fit: legt eine Kurve so auf eine andere, dass die Abweichung am kleinsten wird.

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
}

/// Bezugspunkt der Neigung
pub fn origin(x: &[f64]) -> f64 {
    x.iter().copied().find(|v| v.is_finite()).unwrap_or(0.0)
}

struct Pair {
    ax: Vec<f64>,
    ay: Vec<f64>,
    bx: Vec<f64>,
    by: Vec<f64>,
    x0: f64,
    /// Rauschen von `a` als Varianz
    noise: f64,
    window: (f64, f64),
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
}

type Line = [f64; 3];

impl Pair {
    fn common(&self, dx: f64, most: usize) -> Common {
        let (lo, hi) = (self.window.0.max(self.ax[0]), self.window.1.min(self.ax[self.ax.len() - 1]));
        let sorted = self.bx.windows(2).all(|w| w[0] <= w[1]);
        let range = if sorted { self.bx.partition_point(|x| x + dx < lo)..self.bx.partition_point(|x| x + dx <= hi) } else { 0..self.bx.len() };
        let step = (range.len() / most).max(1);
        let mut c = Common::default();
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
        // Ohne freie Höhe geht die Gerade durch den festen Versatz statt durch den Schwerpunkt.
        let (mb, mx, ma) = if o.y { (mean(&|i| self.b[i]), mean(&|i| self.x[i]), mean(&|i| self.a[i])) } else { (0.0, 0.0, dy) };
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
        [f, if o.y { ma - f * mb - m * mx } else { dy }, m]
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
    let clean = |(x, y): (&[f64], &[f64])| -> (Vec<f64>, Vec<f64>) {
        x.iter().zip(y).filter(|(x, y)| x.is_finite() && y.is_finite()).map(|(x, y)| (*x, *y)).unzip()
    };
    let ((ax, ay), (bx, by)) = (clean(a), clean(b));
    if ax.len() < 3 || bx.len() < 3 {
        return Err("Beide Kurven brauchen mindestens drei Werte.".into());
    }
    let rising = |x: &[f64]| x.windows(2).all(|w| w[0] <= w[1]) && x[0] < x[x.len() - 1];
    if !rising(&ax) || (o.x && !rising(&bx)) {
        return Err("Best-Fit braucht steigende X-Werte.".into());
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
    let p = Pair { x0: origin(b.0), ax, ay, bx, by, noise, window, share };

    let mut dx = start[0];
    if o.x {
        let short = la.min(lb);
        let mut best = p.search(start[0], short * 0.05, o, start[1]);
        if o.wide {
            if let Some(far) = align_x(&p.ax[inside.clone()], &p.ay[inside], &p.bx, &p.by) {
                let other = p.search(far, short * 0.02, o, start[1]);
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
    let mut l = c.solve(o, start[1]);
    let weak = o.scale && (!l[0].is_finite() || l[0] == 0.0 || correlation(&c.a, &c.b).abs() < 0.3);
    if weak {
        // Bei reinem Rauschen ginge der Faktor gegen null und die Kurve würde flach.
        return fit(a, b, start, Some(window), &Options { scale: false, ..*o }).map(|f| Fit { weak: true, ..f });
    }
    if !o.y && !o.scale && !o.tilt {
        l = [1.0, start[1], 0.0];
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
    })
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
    fn ausschnitt_und_fehler() {
        let x: Vec<f64> = (0..1000).map(|i| i as f64).collect();
        // Links passt ein Versatz von 1, rechts einer von 5.
        let a: Vec<f64> = x.iter().map(|x| (x / 20.0).sin() + if *x < 500.0 { 1.0 } else { 5.0 }).collect();
        let b: Vec<f64> = x.iter().map(|x| (x / 20.0).sin()).collect();
        let y = Options { x: false, ..Default::default() };
        near(fit((&x, &a), (&x, &b), [0.0; 2], Some((0.0, 400.0)), &y).unwrap().dy, 1.0, 1e-6);
        near(fit((&x, &a), (&x, &b), [0.0; 2], Some((600.0, 900.0)), &y).unwrap().dy, 5.0, 1e-6);
        assert!(fit((&x, &a), (&x, &b), [5000.0, 0.0], None, &y).is_err());
        assert!(fit((&b, &a), (&x, &b), [0.0; 2], None, &y).is_err());
        assert!(fit((&x[..2], &a[..2]), (&x, &b), [0.0; 2], None, &y).is_err());
        let gap = vec![f64::NAN; 1000];
        assert!(fit((&x, &gap), (&x, &b), [0.0; 2], None, &y).is_err());
    }
}
