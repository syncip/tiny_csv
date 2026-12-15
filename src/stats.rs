//! Statistische Kennwerte und Regression für ausgewählte Messwerte.

/// Kennwerte einer Auswahl
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Summary {
    pub n: usize,
    /// Messpunkte mit dem kleinsten und größten Y
    pub min: [f64; 2],
    pub max: [f64; 2],
    pub mean: f64,
    pub median: f64,
    /// Standardabweichung der Stichprobe (n − 1)
    pub std: f64,
    /// Quadratischer Mittelwert (Effektivwert)
    pub rms: f64,
    /// Kleinstes und größtes X
    pub x: [f64; 2],
}

/// `None`, wenn kein Punkt gültig ist.
pub fn summary(points: &[[f64; 2]]) -> Option<Summary> {
    let first = *points.iter().find(|p| ok(p))?;
    let mut s = Summary { n: 0, min: first, max: first, mean: 0.0, median: 0.0, std: 0.0, rms: 0.0, x: [first[0]; 2] };
    let (mut m2, mut square) = (0.0, 0.0);
    let mut y = Vec::with_capacity(points.len());
    for p in points.iter().filter(|p| ok(p)) {
        s.n += 1;
        if p[1] < s.min[1] {
            s.min = *p;
        }
        if p[1] > s.max[1] {
            s.max = *p;
        }
        s.x = [s.x[0].min(p[0]), s.x[1].max(p[0])];
        let d = p[1] - s.mean;
        s.mean += d / s.n as f64;
        m2 += d * (p[1] - s.mean);
        square += p[1] * p[1];
        y.push(p[1]);
    }
    s.std = if s.n > 1 { (m2 / (s.n - 1) as f64).sqrt() } else { 0.0 };
    s.rms = (square / s.n as f64).sqrt();
    s.median = median(&mut y);
    Some(s)
}

fn ok(p: &[f64; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

/// Median; `v` wird umsortiert und darf nicht leer sein.
pub fn median(v: &mut [f64]) -> f64 {
    let k = v.len() / 2;
    let even = v.len().is_multiple_of(2);
    let (low, mid, _) = v.select_nth_unstable_by(k, f64::total_cmp);
    if even { (low.iter().copied().fold(f64::NEG_INFINITY, f64::max) + *mid) / 2.0 } else { *mid }
}

/// Form der Ausgleichskurve
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Model {
    Linear,
    Quadratic,
    Cubic,
    Exponential,
    /// Polynom beliebigen Grades
    Poly(u8),
    /// y = a·x^b
    Power,
    /// y = a + b·ln x
    Log,
}

/// Höchster Grad eines Polynoms. Darüber schwingen die Kurven zwischen den Punkten nur noch.
pub const MOST_DEGREE: u8 = 9;

impl Model {
    pub const ALL: [(Self, &'static str, &'static str); 4] = [
        (Self::Linear, "Gerade", "Regressionsgerade y = a·x + b"),
        (Self::Quadratic, "Quadratisch", "Parabel y = a·x² + b·x + c"),
        (Self::Cubic, "Kubisch", "Polynom dritten Grades"),
        (Self::Exponential, "Exponentiell", "y = a·e^(b·x). Alle Werte müssen dasselbe Vorzeichen haben."),
    ];

    /// Grad eines Polynoms, sonst `None`
    pub fn degree(self) -> Option<usize> {
        match self {
            Self::Linear => Some(1),
            Self::Quadratic => Some(2),
            Self::Cubic => Some(3),
            Self::Poly(n) => Some(n.clamp(1, MOST_DEGREE) as usize),
            _ => None,
        }
    }

    /// Name zum Anzeigen
    pub fn name(self) -> String {
        match self {
            Self::Poly(n) => format!("Polynom {}. Grades", n.clamp(1, MOST_DEGREE)),
            Self::Power => "Potenz".into(),
            Self::Log => "Logarithmisch".into(),
            m => Self::ALL.iter().find(|a| a.0 == m).map_or(String::new(), |a| a.1.into()),
        }
    }

    /// Rechnet mit X selbst statt ab einem Bezugspunkt
    pub fn raw_x(self) -> bool {
        matches!(self, Self::Power | Self::Log)
    }

    /// Zahl der freien Größen
    fn terms(self) -> usize {
        self.degree().map_or(2, |d| d + 1)
    }
}

/// Ausgleichskurve nach kleinsten Quadraten
#[derive(Clone, Debug, PartialEq)]
pub struct Regression {
    pub model: Model,
    /// Vorfaktoren in `t = (x − mid) / half`, aufsteigend; bei `Exponential` sind es `a` und `b`.
    c: Vec<f64>,
    mid: f64,
    half: f64,
    /// Bestimmtheitsmaß: 1 heißt, die Kurve trifft alle Punkte.
    pub r2: f64,
    /// Streuung der Punkte um die Kurve
    pub rest: f64,
}

pub fn regression(points: &[[f64; 2]], model: Model) -> Result<Regression, String> {
    let p: Vec<[f64; 2]> = points.iter().filter(|p| ok(p)).copied().collect();
    let k = model.terms();
    if p.len() < k {
        return Err(format!("Dafür braucht es mindestens {k} Punkte."));
    }
    let (lo, hi) = p.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |s, p| (s.0.min(p[0]), s.1.max(p[0])));
    let (mid, half) = ((lo + hi) / 2.0, (hi - lo) / 2.0);
    if half <= 0.0 {
        return Err("Alle Punkte liegen am selben X.".into());
    }
    let t = |x: f64| (x - mid) / half;
    let mut c = vec![];
    if model.raw_x() && p.iter().any(|p| p[0] <= 0.0) {
        return Err(format!("{} geht nur, wenn alle X-Werte größer als null sind.", model.name()));
    }
    if model == Model::Log {
        // Gerade über ln x, dafür reichen die Normalgleichungen.
        c = polynomial(&p.iter().map(|p| [p[0].ln(), p[1]]).collect::<Vec<_>>(), 2).ok_or(UNSTABLE)?;
    } else if matches!(model, Model::Exponential | Model::Power) {
        let sign = p[0][1].signum();
        if p.iter().any(|p| p[1] * sign <= 0.0) {
            return Err(format!("{} geht nur, wenn alle Werte dasselbe Vorzeichen haben.", model.name()));
        }
        // Beide sind y = a·e^(b·g(x)): mit g = t beim Exponential, g = ln x bei der Potenz.
        let g = |x: f64| if model == Model::Power { x.ln() } else { t(x) };
        // Anfang über den Logarithmus, dann genau auf den Werten selbst
        let line = polynomial(&p.iter().map(|p| [g(p[0]), (p[1] * sign).ln()]).collect::<Vec<_>>(), 2).ok_or(UNSTABLE)?;
        let (mut a, mut b) = (line[0].exp() * sign, line[1]);
        let cost = |a: f64, b: f64| p.iter().map(|p| (p[1] - a * (b * g(p[0])).exp()).powi(2)).sum::<f64>();
        let mut now = cost(a, b);
        for _ in 0..50 {
            let (mut aa, mut ab, mut bb, mut ra, mut rb) = (0.0, 0.0, 0.0, 0.0, 0.0);
            for q in &p {
                let x = g(q[0]);
                let e = (b * x).exp();
                let (da, db, r) = (e, a * x * e, q[1] - a * e);
                (aa, ab, bb, ra, rb) = (aa + da * da, ab + da * db, bb + db * db, ra + da * r, rb + db * r);
            }
            let det = aa * bb - ab * ab;
            let step = [(ra * bb - rb * ab) / det, (rb * aa - ra * ab) / det];
            let Some((next, f)) = (0..20).map(|k| 0.5f64.powi(k)).map(|f| (cost(a + f * step[0], b + f * step[1]), f)).find(|n| n.0 < now) else { break };
            (a, b) = (a + f * step[0], b + f * step[1]);
            let done = now - next <= now * 1e-14;
            now = next;
            if done {
                break;
            }
        }
        c.extend([a, b]);
    } else {
        c = polynomial(&p.iter().map(|p| [t(p[0]), p[1]]).collect::<Vec<_>>(), k).ok_or(UNSTABLE)?;
    }
    let mut r = Regression { model, c, mid, half, r2: 0.0, rest: 0.0 };
    let mean = p.iter().map(|p| p[1]).sum::<f64>() / p.len() as f64;
    let (miss, all) = p.iter().fold((0.0, 0.0), |s, p| (s.0 + (p[1] - r.at(p[0])).powi(2), s.1 + (p[1] - mean).powi(2)));
    r.r2 = if all > 0.0 { 1.0 - miss / all } else { 1.0 };
    r.rest = (miss / p.len() as f64).sqrt();
    Ok(r)
}

const UNSTABLE: &str = "Für diese Form liegen die Punkte an zu wenigen verschiedenen X.";

/// Vorfaktoren aufsteigend, aus den Normalgleichungen. `x` liegt zwischen −1 und 1, das hält sie gutmütig.
fn polynomial(p: &[[f64; 2]], k: usize) -> Option<Vec<f64>> {
    let mut m = vec![vec![0.0; k + 1]; k];
    let mean = p.iter().map(|p| p[1]).sum::<f64>() / p.len() as f64;
    for [x, y] in p {
        for (i, row) in m.iter_mut().enumerate() {
            for (j, v) in row[..k].iter_mut().enumerate() {
                *v += x.powi((i + j) as i32);
            }
            row[k] += x.powi(i as i32) * (y - mean);
        }
    }
    let mut c = solve(m)?;
    c[0] += mean;
    Some(c)
}

/// Löst ein kleines Gleichungssystem; die letzte Spalte ist die rechte Seite.
pub fn solve(mut m: Vec<Vec<f64>>) -> Option<Vec<f64>> {
    let k = m.len();
    let scale = m.iter().flat_map(|r| &r[..k]).fold(0.0f64, |s, v| s.max(v.abs()));
    for i in 0..k {
        let p = (i..k).max_by(|a, b| m[*a][i].abs().total_cmp(&m[*b][i].abs()))?;
        m.swap(i, p);
        if m[i][i].abs() <= scale * 1e-11 {
            return None;
        }
        for r in i + 1..k {
            let f = m[r][i] / m[i][i];
            for c in i..=k {
                let v = m[i][c];
                m[r][c] -= f * v;
            }
        }
    }
    let mut x = vec![0.0; k];
    for i in (0..k).rev() {
        x[i] = (m[i][k] - (i + 1..k).map(|j| m[i][j] * x[j]).sum::<f64>()) / m[i][i];
    }
    Some(x)
}

impl Regression {
    pub fn at(&self, x: f64) -> f64 {
        match self.model {
            Model::Power => return self.c[0] * x.powf(self.c[1]),
            Model::Log => return self.c[0] + self.c[1] * x.ln(),
            _ => {}
        }
        let t = (x - self.mid) / self.half;
        if self.model == Model::Exponential {
            return self.c[0] * (self.c[1] * t).exp();
        }
        self.c.iter().rev().fold(0.0, |s, c| s * t + c)
    }

    /// Vorfaktoren zu `x − x0`, aufsteigend; bei `Exponential` `a` und `b`.
    pub fn factors(&self, x0: f64) -> Vec<f64> {
        if self.model.raw_x() {
            return self.c.clone();
        }
        let (m, h) = (self.mid - x0, self.half);
        if self.model == Model::Exponential {
            return vec![self.c[0] * (-self.c[1] * m / h).exp(), self.c[1] / h];
        }
        // Horner mit dem Faktor (u − m) / h
        let mut out = vec![0.0; self.c.len()];
        for c in self.c.iter().rev() {
            let old = out.clone();
            for (k, o) in out.iter_mut().enumerate() {
                let below = if k > 0 { old[k - 1] } else { 0.0 };
                *o = (below - m * old[k]) / h;
            }
            out[0] += c;
        }
        out
    }

    /// Gleichung zum Ablesen, `x` zählt ab `x0`.
    pub fn text(&self, x0: f64, num: fn(f64) -> String) -> String {
        let f = self.factors(x0);
        let sign = |v: f64| if v < 0.0 { " − " } else { " + " };
        match self.model {
            Model::Exponential => return format!("y = {} · e^({} · x)", num(f[0]), num(f[1])),
            Model::Power => return format!("y = {} · x^{}", num(f[0]), num(f[1])),
            Model::Log => return format!("y = {}{}{} · ln(x)", num(f[0]), sign(f[1]), num(f[1].abs())),
            _ => {}
        }
        let mut t = String::from("y =");
        for (k, v) in f.iter().enumerate().rev() {
            let first = k + 1 == f.len();
            t += match (first, *v < 0.0) {
                (true, false) => " ",
                (true, true) => " −",
                (false, false) => " + ",
                (false, true) => " − ",
            };
            t += &num(v.abs());
            t += &power(k);
        }
        t
    }
}

/// „ · x“ mit hochgestellter Potenz
fn power(k: usize) -> String {
    const UP: [char; 10] = ['⁰', '¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹'];
    match k {
        0 => String::new(),
        1 => " · x".into(),
        _ => format!(" · x{}", k.to_string().chars().map(|c| UP[c.to_digit(10).unwrap_or(0) as usize]).collect::<String>()),
    }
}

/// Laufende Summen über Werte `z(x, y)`, aus denen Kennwerte und Ausgleichsflächen folgen.
/// X und Y werden auf −1 bis 1 umgerechnet, Z zählt ab `z0`; so bleiben die Summen gutmütig.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sums {
    pub n: f64,
    mid: [f64; 2],
    half: [f64; 2],
    z0: f64,
    /// Summen der Produkte von 1, u, v, u², u·v, v² untereinander und mit z
    m: [[f64; 7]; 6],
    zz: f64,
}

/// Ausgleichsfläche um die Mitte des Bereichs
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceFit {
    /// Vorfaktoren zu 1, x, y, x², x·y, y², gezählt ab der Mitte
    pub c: [f64; 6],
    pub r2: f64,
    /// Streuung um die Fläche
    pub rest: f64,
}

impl Sums {
    pub fn new(x: [f64; 2], y: [f64; 2]) -> Self {
        let half = |r: [f64; 2]| ((r[1] - r[0]) / 2.0).max(1e-300);
        let mid = [(x[0] + x[1]) / 2.0, (y[0] + y[1]) / 2.0];
        Self { n: 0.0, mid, half: [half(x), half(y)], z0: f64::NAN, m: [[0.0; 7]; 6], zz: 0.0 }
    }

    /// Dieselbe Einteilung ohne Werte
    pub fn empty(&self) -> Self {
        Self { n: 0.0, m: [[0.0; 7]; 6], zz: 0.0, ..*self }
    }

    pub fn add(&mut self, x: f64, y: f64, z: f64) {
        if self.z0.is_nan() {
            self.z0 = z;
        }
        let (u, v, z) = ((x - self.mid[0]) / self.half[0], (y - self.mid[1]) / self.half[1], z - self.z0);
        let t = [1.0, u, v, u * u, u * v, v * v, z];
        for (i, row) in self.m.iter_mut().enumerate() {
            for j in i..7 {
                row[j] += t[i] * t[j];
            }
        }
        self.zz += z * z;
        self.n += 1.0;
    }

    pub fn merge(&mut self, o: &Self) {
        if o.n == 0.0 {
            return;
        }
        if self.n == 0.0 {
            *self = *o;
            return;
        }
        // Auf denselben Nullpunkt in Z umrechnen
        let d = o.z0 - self.z0;
        for i in 0..6 {
            for j in i..6 {
                self.m[i][j] += o.m[i][j];
            }
            self.m[i][6] += o.m[i][6] + d * o.m[0][i];
        }
        self.zz += o.zz + 2.0 * d * o.m[0][6] + d * d * o.n;
        self.n += o.n;
    }

    pub fn mean(&self) -> f64 {
        self.z0 + self.m[0][6] / self.n
    }

    /// Quadratsumme um den Mittelwert
    fn around(&self) -> f64 {
        (self.zz - self.m[0][6] * self.m[0][6] / self.n).max(0.0)
    }

    pub fn std(&self) -> f64 {
        if self.n > 1.0 { (self.around() / (self.n - 1.0)).sqrt() } else { 0.0 }
    }

    pub fn rms(&self) -> f64 {
        (self.around() / self.n + self.mean().powi(2)).sqrt()
    }

    /// Ebene mit `terms` = 3, quadratische Fläche mit 6
    pub fn fit(&self, terms: usize) -> Option<SurfaceFit> {
        if self.n < terms as f64 {
            return None;
        }
        let m = (0..terms).map(|i| (0..=terms).map(|j| if j == terms { self.m[i][6] } else { self.m[i.min(j)][i.max(j)] }).collect()).collect();
        let k = solve(m)?;
        let hit: f64 = k.iter().enumerate().map(|(i, k)| k * self.m[i][6]).sum();
        let (miss, all) = ((self.zz - hit).max(0.0), self.around());
        let [hx, hy] = self.half;
        let mut c = [0.0; 6];
        c.iter_mut().zip(&k).zip([1.0, hx, hy, hx * hx, hx * hy, hy * hy]).for_each(|((c, k), h)| *c = k / h);
        c[0] += self.z0;
        Some(SurfaceFit { c, r2: if all > 0.0 { 1.0 - miss / all } else { 1.0 }, rest: (miss / self.n).sqrt() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f64, b: f64) {
        assert!((a - b).abs() <= 1e-9 * b.abs().max(1.0), "{a} statt {b}");
    }

    #[test]
    fn kennwerte() {
        let p = [[1.0, 2.0], [2.0, 4.0], [3.0, f64::NAN], [4.0, 4.0], [5.0, 4.0], [6.0, 5.0], [7.0, 5.0], [8.0, 7.0], [9.0, 9.0]];
        let s = summary(&p).unwrap();
        assert_eq!((s.n, s.min, s.max, s.x), (8, [1.0, 2.0], [9.0, 9.0], [1.0, 9.0]));
        near(s.mean, 5.0);
        near(s.median, 4.5);
        near(s.std, (32.0f64 / 7.0).sqrt());
        near(s.rms, 29f64.sqrt());
        near(summary(&p[..4]).unwrap().median, 4.0);
        near(summary(&p[..1]).unwrap().median, 2.0);
        assert!(summary(&[[1.0, f64::NAN]]).is_none() && summary(&[]).is_none());
    }

    #[test]
    fn ausgleichskurven() {
        // Weit weg vom Nullpunkt, wie bei Zeitstempeln
        let x = |i: i32| 1.7e9 + i as f64 * 0.5;
        let cubic = |x: f64| 3.0 - 2.0 * x + 0.5 * x * x - 0.01 * x * x * x;
        let p: Vec<_> = (0..200).map(|i| [x(i), cubic(x(i) - x(0))]).collect();
        let r = regression(&p, Model::Cubic).unwrap();
        r.factors(x(0)).iter().zip([3.0, -2.0, 0.5, -0.01]).for_each(|(a, b)| assert!((a - b).abs() < 1e-6, "{a} statt {b}"));
        assert!(r.r2 > 1.0 - 1e-12 && r.rest < 1e-6);
        let p: Vec<_> = (0..50).map(|i| [i as f64, 2.0 * i as f64 + 1.0 + if i % 2 == 0 { 0.1 } else { -0.1 }]).collect();
        let r = regression(&p, Model::Linear).unwrap();
        assert!((r.factors(0.0)[1] - 2.0).abs() < 1e-3 && (r.rest - 0.1).abs() < 1e-3 && r.r2 < 1.0);
        let p: Vec<_> = (0..50).map(|i| [i as f64, -4.0 * (-0.1 * i as f64).exp()]).collect();
        let f = regression(&p, Model::Exponential).unwrap().factors(0.0);
        near(f[0], -4.0);
        near(f[1], -0.1);
        assert!(regression(&[[0.0, 1.0], [1.0, -1.0]], Model::Exponential).is_err());
        assert!(regression(&[[0.0, 1.0], [0.0, 2.0]], Model::Linear).is_err());
        assert!(regression(&[[0.0, 1.0], [0.0, 2.0], [1.0, 2.0]], Model::Quadratic).is_err(), "nur zwei verschiedene X");
        let text = regression(&[[0.0, 1.0], [1.0, 0.0], [2.0, 3.0]], Model::Quadratic).unwrap().text(0.0, |v| format!("{v:.1}"));
        assert_eq!(text, "y = 2.0 · x² − 3.0 · x + 1.0");
    }

    #[test]
    fn weitere_ausgleichskurven() {
        let p: Vec<[f64; 2]> = (1..=40).map(|i| f64::from(i) / 4.0).map(|x| [x, 3.0 * x.powf(1.7)]).collect();
        let f = regression(&p, Model::Power).unwrap();
        near(f.factors(5.0)[0], 3.0);
        near(f.factors(0.0)[1], 1.7);
        assert!(f.r2 > 0.999999 && f.text(0.0, |v| format!("{v:.1}")) == "y = 3.0 · x^1.7");
        let p: Vec<[f64; 2]> = (1..=40).map(|i| f64::from(i)).map(|x| [x, 2.0 - 0.5 * x.ln()]).collect();
        let f = regression(&p, Model::Log).unwrap();
        assert_eq!(f.text(0.0, |v| format!("{v:.1}")), "y = 2.0 − 0.5 · ln(x)");
        assert!(regression(&[[0.0, 1.0], [1.0, 2.0]], Model::Log).is_err());
        // Polynom fünften Grades trifft genau
        let p: Vec<[f64; 2]> = (0..60).map(|i| f64::from(i) / 10.0 - 3.0).map(|x| [x, 1.0 - x + 0.5 * x.powi(5)]).collect();
        let f = regression(&p, Model::Poly(5)).unwrap();
        let k = f.factors(0.0);
        assert_eq!(k.len(), 6);
        near(k[5], 0.5);
        near(k[1], -1.0);
        assert!(f.text(0.0, |v| format!("{v:.1}")).starts_with("y = 0.5 · x⁵ "));
        assert_eq!(Model::Poly(5).name(), "Polynom 5. Grades");
    }

    #[test]
    fn ausgleichsflaechen() {
        let z = |x: f64, y: f64| 1000.0 + 0.5 * x - 2.0 * y + 0.01 * x * x;
        let cells: Vec<_> = (0..400).map(|i| ((i % 20) as f64 + 0.5, (i / 20) as f64 + 0.5)).collect();
        let mut s = Sums::new([0.0, 20.0], [0.0, 20.0]);
        // In Teilen, wie sie aus mehreren Prozessorkernen kommen
        for part in cells.chunks(37) {
            let mut t = s.empty();
            part.iter().for_each(|(x, y)| t.add(*x, *y, z(*x, *y)));
            s.merge(&t);
        }
        let v: Vec<[f64; 2]> = cells.iter().map(|(x, y)| [0.0, z(*x, *y)]).collect();
        let want = summary(&v).unwrap();
        for (a, b) in [(s.n, 400.0), (s.mean(), want.mean), (s.std(), want.std), (s.rms(), want.rms)] {
            assert!((a - b).abs() < 1e-7, "{a} statt {b}");
        }
        let q = s.fit(6).unwrap();
        // Um die Mitte (10, 10): Neigung in X 0,5 + 2 · 0,01 · 10
        for (a, b) in q.c.iter().zip([z(10.0, 10.0), 0.7, -2.0, 0.01, 0.0, 0.0]) {
            assert!((a - b).abs() < 1e-6, "{a} statt {b}");
        }
        assert!(q.r2 > 0.999999 && q.rest < 1e-3 && s.fit(3).unwrap().r2 < q.r2);
        let mut one = Sums::new([3.0, 4.0], [5.0, 6.0]);
        one.add(3.5, 5.5, 7.0);
        assert_eq!((one.mean(), one.std(), one.fit(3)), (7.0, 0.0, None));
    }
}
