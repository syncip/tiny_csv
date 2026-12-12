//! Rasterdaten für Heatmap und 3D: verdichtete Übersicht plus Nachladen von Details.
//!
//! Eine Scannerdatei mit 2050 × 1.000.000 Werten passt nicht sinnvoll in den Speicher.
//! Die Übersicht fasst deshalb Zeilen (und notfalls Spalten) zu Zellen mit Mittel, Minimum
//! und Maximum zusammen. Reicht ihre Auflösung nicht, wird der sichtbare Ausschnitt
//! direkt aus der Datei gelesen.

use super::job::Progress;
use super::layout::{Cloud, Form, Layout, Order};
use super::view::{Axis, RowSrc, View};
use rayon::prelude::*;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Agg {
    Mean,
    Min,
    Max,
}

#[derive(Clone, PartialEq, Debug)]
pub struct GridSpec {
    /// Logische Spalten, die zum Raster gehören.
    pub cols: Range<usize>,
    /// Werte außerhalb gelten als ungültig (Scanner-Aussetzer).
    pub valid: (f32, f32),
    pub x: Axis,
    pub y: Axis,
    /// Abstand der Z-Spalten in X; nur von Belang, wenn X und Y aus Spalten kommen.
    pub dx: f64,
}

impl GridSpec {
    pub fn new(cols: Range<usize>) -> Self {
        Self { cols, valid: (f32::NEG_INFINITY, f32::INFINITY), x: Axis::Row, y: Axis::Row, dx: 1.0 }
    }

    /// Was die Zuordnung bestimmt, also alles außer dem Gültigkeitsbereich.
    pub fn same_layout(&self, o: &Self) -> bool {
        (&self.cols, self.x, self.y, self.dx.to_bits()) == (&o.cols, o.x, o.y, o.dx.to_bits())
    }
}

/// Verdichtete Zellen; `fx`/`fy` sind Rastereinheiten (Quellspalten bzw. -zeilen) je Zelle.
/// Bei vertauschten Achsen liegt die Tabelle hier ungedreht.
pub struct Overview {
    pub spec: GridSpec,
    pub layout: Arc<Layout>,
    pub nx: usize,
    pub ny: usize,
    pub fx: f64,
    pub fy: f64,
    pub mean: Vec<f32>,
    pub min: Vec<f32>,
    pub max: Vec<f32>,
}

/// Ausschnitt in Rastereinheiten, X und Y wie angezeigt.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rect {
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
}

#[derive(Clone, Debug)]
pub struct Raster {
    pub w: usize,
    pub h: usize,
    pub rect: Rect,
    pub vals: Vec<f32>,
}

impl Raster {
    pub fn range(&self) -> Option<(f32, f32)> {
        let r = self
            .vals
            .par_iter()
            .filter(|v| v.is_finite())
            .fold(|| (f32::MAX, f32::MIN), |a, &v| (a.0.min(v), a.1.max(v)))
            .reduce(|| (f32::MAX, f32::MIN), |a, b| (a.0.min(b.0), a.1.max(b.1)));
        (r.0 <= r.1).then_some(r)
    }

    /// Wertebereich ohne Ausreißer, z. B. `0.005` für 0,5 % bis 99,5 %.
    pub fn quantiles(&self, q: f32) -> Option<(f32, f32)> {
        let step = (self.vals.len() / 200_000).max(1);
        let mut v: Vec<f32> = self.vals.iter().step_by(step).copied().filter(|v| v.is_finite()).collect();
        if v.is_empty() {
            return None;
        }
        v.sort_unstable_by(f32::total_cmp);
        let at = |q: f32| v[((v.len() - 1) as f32 * q) as usize];
        Some((at(q), at(1.0 - q)))
    }

    /// Ausgleichsebene `a + b·x + c·y` in Quellkoordinaten.
    pub fn plane(&self) -> [f64; 3] {
        let (dx, dy) = (self.rect.x1 - self.rect.x0, self.rect.y1 - self.rect.y0);
        let (mut n, mut sz) = (0.0, 0.0);
        let mut s = [0.0f64; 7]; // u, v, uu, vv, uv, uz, vz
        for (i, &z) in self.vals.iter().enumerate().filter(|(_, z)| z.is_finite()) {
            let u = ((i % self.w) as f64 + 0.5) / self.w as f64 - 0.5;
            let v = ((i / self.w) as f64 + 0.5) / self.h as f64 - 0.5;
            let z = z as f64;
            n += 1.0;
            sz += z;
            for (a, b) in s.iter_mut().zip([u, v, u * u, v * v, u * v, u * z, v * z]) {
                *a += b;
            }
        }
        if n < 1.0 {
            return [0.0; 3];
        }
        let (mu, mv, mz) = (s[0] / n, s[1] / n, sz / n);
        let (uu, vv, uv) = (s[2] / n - mu * mu, s[3] / n - mv * mv, s[4] / n - mu * mv);
        let (uz, vz) = (s[5] / n - mu * mz, s[6] / n - mv * mz);
        let det = uu * vv - uv * uv;
        let (b, c) = if det > 1e-12 {
            ((uz * vv - vz * uv) / det, (vz * uu - uz * uv) / det)
        } else if uu > 1e-12 {
            (uz / uu, 0.0)
        } else if vv > 1e-12 {
            (0.0, vz / vv)
        } else {
            (0.0, 0.0)
        };
        let a = mz - b * mu - c * mv;
        let (bx, cy) = (b / dx, c / dy);
        let (xm, ym) = (self.rect.x0 + dx / 2.0, self.rect.y0 + dy / 2.0);
        [a - bx * xm - cy * ym, bx, cy]
    }

    pub fn subtract(&mut self, p: [f64; 3]) {
        let (sx, sy) = ((self.rect.x1 - self.rect.x0) / self.w as f64, (self.rect.y1 - self.rect.y0) / self.h as f64);
        let (x0, y0, w) = (self.rect.x0, self.rect.y0, self.w);
        self.vals.par_chunks_mut(w).enumerate().for_each(|(j, row)| {
            let base = p[0] + p[2] * (y0 + (j as f64 + 0.5) * sy);
            for (i, v) in row.iter_mut().enumerate() {
                *v = (*v as f64 - base - p[1] * (x0 + (i as f64 + 0.5) * sx)) as f32;
            }
        });
    }
}

/// Mittel/Min/Max mehrerer Werte ohne NaN.
#[derive(Clone, Copy)]
struct Acc {
    sum: f64,
    n: u32,
    min: f32,
    max: f32,
}

impl Acc {
    const EMPTY: Acc = Acc { sum: 0.0, n: 0, min: f32::INFINITY, max: f32::NEG_INFINITY };

    #[inline]
    fn add(&mut self, v: f32) {
        if !v.is_nan() {
            self.sum += v as f64;
            self.n += 1;
            self.min = self.min.min(v);
            self.max = self.max.max(v);
        }
    }

    #[inline]
    fn get(&self, agg: Agg) -> f32 {
        match agg {
            _ if self.n == 0 => f32::NAN,
            Agg::Mean => (self.sum / self.n as f64) as f32,
            Agg::Min => self.min,
            Agg::Max => self.max,
        }
    }
}

impl Rect {
    fn swap(self) -> Self {
        Self { x0: self.y0, x1: self.y1, y0: self.x0, y1: self.x1 }
    }
}

impl Raster {
    fn transpose(self) -> Self {
        let mut vals = vec![f32::NAN; self.vals.len()];
        vals.par_chunks_mut(self.h.max(1)).enumerate().for_each(|(i, out)| {
            for (j, o) in out.iter_mut().enumerate() {
                *o = self.vals[j * self.w + i];
            }
        });
        Self { w: self.h, h: self.w, rect: self.rect.swap(), vals }
    }
}

fn read_row(v: &View, s: &GridSpec, row: u64, src: RowSrc, line: &[u8], buf: &mut [f32]) {
    v.row_f32(row, src, line, s.cols.clone(), buf);
    if s.valid != (f32::NEG_INFINITY, f32::INFINITY) {
        for x in buf {
            if !(*x >= s.valid.0 && *x <= s.valid.1) {
                *x = f32::NAN;
            }
        }
    }
}

/// Grobe Sofortansicht aus gleichmäßig verteilten Einzelzeilen. Punktwolken haben keine.
pub fn preview(v: &View, s: &GridSpec, l: &Arc<Layout>, rows: usize) -> Option<Overview> {
    let w = s.cols.len();
    let total = match &l.form {
        Form::Plain => l.size[1],
        Form::Rows { flip, .. } => l.size[if *flip { 0 } else { 1 }],
        Form::Cloud(_) => return None,
    };
    let ny = (total as usize).min(rows);
    let fy = total / ny.max(1) as f64;
    let mut mean = vec![f32::NAN; w * ny];
    mean.par_chunks_mut(w.max(1)).enumerate().for_each(|(j, out)| {
        let mut read = |r, src, line: &[u8]| read_row(v, s, r, src, line, out);
        if let Form::Rows { order, .. } = &l.form {
            let r = order.pick(j as f64 * fy, (j + 1) as f64 * fy);
            let m = (r.start + r.end) / 2;
            if !r.is_empty() {
                order.visit(v, m..m + 1, read);
            }
        } else {
            let row = v.fmt.data_start + ((j as f64 + 0.5) * fy) as u64;
            v.for_rows(row..row + 1, &mut read);
        }
    });
    let (spec, layout) = (s.clone(), l.clone());
    Some(Overview { spec, layout, nx: w, ny, fx: 1.0, fy, min: mean.clone(), max: mean.clone(), mean })
}

/// Erkennt Ersatzwerte für Aussetzer (z. B. −999): mehrfach exakt gleich und weit ab vom Rest.
/// Liefert den Ersatzwert und einen Gültigkeitsbereich, der ihn ausschließt.
pub fn find_dropouts(vals: &[f32]) -> Option<(f32, (f32, f32))> {
    let mut v: Vec<f32> = vals.iter().copied().filter(|v| v.is_finite()).collect();
    if v.len() < 100 {
        return None;
    }
    v.par_sort_unstable_by(f32::total_cmp);
    let n = v.len();
    let (lo, hi) = (v[n / 20], v[n - 1 - n / 20]);
    let far = (hi - lo).max(1e-6) * 5.0;
    let (min, max) = (v[0], v[n - 1]);
    if min < lo - far && v[2] == min {
        Some((min, ((min + lo) / 2.0, f32::INFINITY)))
    } else if max > hi + far && v[n - 3] == max {
        Some((max, (f32::NEG_INFINITY, (max + hi) / 2.0)))
    } else {
        None
    }
}

/// Vollständiger Durchlauf über alle Werte mit höchstens `budget` Zellen.
pub fn build(v: &View, s: &GridSpec, l: &Arc<Layout>, budget: usize, p: &Progress) -> Option<Overview> {
    let order = match &l.form {
        Form::Cloud(c) => return cloud(v, s, l, c, budget, p),
        Form::Rows { order, .. } => Some(order),
        Form::Plain => None,
    };
    let rows = l.size[if l.flipped() { 0 } else { 1 }] as usize;
    let w = s.cols.len();
    let mut fx = 1;
    while w.div_ceil(fx) > 4096 {
        fx += 1;
    }
    let nx = w.div_ceil(fx);
    let fy = (rows * nx).div_ceil(budget.max(nx)).max(1);
    let ny = rows.div_ceil(fy);
    p.total.store(order.map_or(rows, |o| o.len()) as u64, Relaxed);
    let mut o = Overview {
        spec: s.clone(),
        layout: l.clone(),
        nx,
        ny,
        fx: fx as f64,
        fy: fy as f64,
        mean: vec![f32::NAN; nx * ny],
        min: vec![f32::NAN; nx * ny],
        max: vec![f32::NAN; nx * ny],
    };
    if nx == 0 {
        return Some(o);
    }
    o.mean
        .par_chunks_mut(nx)
        .zip(o.min.par_chunks_mut(nx))
        .zip(o.max.par_chunks_mut(nx))
        .enumerate()
        .for_each_init(
            || (vec![0f32; w], vec![Acc::EMPTY; nx]),
            |(buf, acc), (j, ((mean, min), max))| {
                if p.cancelled() {
                    return;
                }
                acc.fill(Acc::EMPTY);
                let n = fy.min(rows - j * fy);
                let mut read = |r, src, line: &[u8]| {
                    read_row(v, s, r, src, line, buf);
                    for (i, x) in buf.iter().enumerate() {
                        acc[i / fx].add(*x);
                    }
                };
                let n = if let Some(order) = order {
                    let r = order.pick((j * fy) as f64, (j * fy + n) as f64);
                    order.visit(v, r.clone(), read);
                    r.len()
                } else {
                    let a = v.fmt.data_start + (j * fy) as u64;
                    v.for_rows(a..a + n as u64, &mut read);
                    n
                };
                for (i, a) in acc.iter().enumerate() {
                    mean[i] = a.get(Agg::Mean);
                    min[i] = a.get(Agg::Min);
                    max[i] = a.get(Agg::Max);
                }
                p.add(n as u64);
            },
        );
    (!p.cancelled()).then_some(o)
}

/// Verteilt Einzelpunkte oder versetzte Profile auf ein gleichmäßiges Raster.
fn cloud(v: &View, s: &GridSpec, l: &Arc<Layout>, c: &Cloud, budget: usize, p: &Progress) -> Option<Overview> {
    let (gx, gy) = (l.size[0] as usize, l.size[1] as usize);
    let fx = gx.div_ceil(4096).max(1);
    let nx = gx.div_ceil(fx);
    let fy = (gy * nx).div_ceil(budget.max(nx)).max(1);
    let ny = gy.div_ceil(fy);
    p.total.store(c.order.len() as u64, Relaxed);
    let mut cells = vec![[f32::NAN; 3]; nx * ny];
    let ok = |z: f32| z >= s.valid.0 && z <= s.valid.1;
    cells.par_chunks_mut(nx).enumerate().for_each_init(
        || (vec![0f32; s.cols.len()], vec![Acc::EMPTY; nx]),
        |(buf, acc), (j, out)| {
            if p.cancelled() {
                return;
            }
            acc.fill(Acc::EMPTY);
            let ranks = c.order.within((j * fy) as f64, ((j + 1) * fy) as f64);
            let n = ranks.len() as u64;
            let mut put = |x: f64, z: f32| {
                if let Some(a) = (x >= 0.0).then(|| acc.get_mut(x as usize / fx)).flatten() {
                    a.add(z);
                }
            };
            if let Some(zs) = &c.zs {
                for r in ranks.map(|r| c.order.row(r) as usize) {
                    put(c.xs[r] as f64, if ok(zs[r]) { zs[r] } else { f32::NAN });
                }
            } else {
                c.order.visit(v, ranks, |r, src, line| {
                    read_row(v, s, r, src, line, buf);
                    let x = c.xs[(r - v.fmt.data_start) as usize] as f64;
                    for (i, z) in buf.iter().enumerate() {
                        put(x + i as f64 * c.dx, *z);
                    }
                });
            }
            for (o, a) in out.iter_mut().zip(acc.iter()) {
                *o = [a.get(Agg::Mean), a.get(Agg::Min), a.get(Agg::Max)];
            }
            p.add(n);
        },
    );
    if c.scattered {
        for _ in 0..3 {
            fill(&mut cells, nx);
        }
    }
    let part = |k: usize| cells.par_iter().map(|c| c[k]).collect::<Vec<f32>>();
    let (mean, min, max) = (part(0), part(1), part(2));
    let (spec, layout) = (s.clone(), l.clone());
    (!p.cancelled()).then_some(Overview { spec, layout, nx, ny, fx: fx as f64, fy: fy as f64, mean, min, max })
}

/// Füllt leere Zellen, die überwiegend von Werten umgeben sind, mit deren Mittel.
fn fill(cells: &mut [[f32; 3]], nx: usize) {
    let old = cells.to_vec();
    let ny = old.len() / nx;
    cells.par_chunks_mut(nx).enumerate().for_each(|(j, row)| {
        for (i, c) in row.iter_mut().enumerate().filter(|(_, c)| c[0].is_nan()) {
            let (mut n, mut sum) = (0, [0f32; 3]);
            for y in j.saturating_sub(1)..(j + 2).min(ny) {
                for q in &old[y * nx + i.saturating_sub(1)..y * nx + (i + 2).min(nx)] {
                    if !q[0].is_nan() {
                        n += 1;
                        (0..3).for_each(|k| sum[k] += q[k]);
                    }
                }
            }
            if n >= 4 {
                *c = sum.map(|s| s / n as f32);
            }
        }
    });
}

impl Overview {
    pub fn full(&self) -> Rect {
        Rect { x0: 0.0, x1: self.layout.size[0], y0: 0.0, y1: self.layout.size[1] }
    }

    /// Rastert einen Ausschnitt aus der Übersicht.
    pub fn sample(&self, r: Rect, w: usize, h: usize, agg: Agg) -> Raster {
        if self.layout.flipped() { self.sample_table(r.swap(), h, w, agg).transpose() } else { self.sample_table(r, w, h, agg) }
    }

    fn sample_table(&self, r: Rect, w: usize, h: usize, agg: Agg) -> Raster {
        let src = match agg {
            Agg::Mean => &self.mean,
            Agg::Min => &self.min,
            Agg::Max => &self.max,
        };
        let bins = |a: f64, b: f64, n: usize, f: f64, len: usize| -> Vec<Range<usize>> {
            (0..n)
                .map(|i| {
                    let lo = (a + (b - a) * i as f64 / n as f64) / f;
                    let hi = (a + (b - a) * (i + 1) as f64 / n as f64) / f;
                    if hi <= 0.0 || lo >= len as f64 {
                        return 0..0;
                    }
                    if hi - lo <= 1.0 {
                        let m = (((lo + hi) / 2.0).max(0.0) as usize).min(len - 1);
                        return m..m + 1;
                    }
                    let a = (lo.round().max(0.0) as usize).min(len - 1);
                    a..(hi.round() as usize).clamp(a + 1, len)
                })
                .collect()
        };
        let xs = bins(r.x0, r.x1, w, self.fx, self.nx);
        let ys = bins(r.y0, r.y1, h, self.fy, self.ny);
        let mut vals = vec![f32::NAN; w * h];
        vals.par_chunks_mut(w.max(1)).zip(ys).for_each(|(out, ry)| {
            if ry.len() == 1 {
                let line = &src[ry.start * self.nx..][..self.nx];
                for (o, rx) in out.iter_mut().zip(&xs) {
                    *o = if rx.len() == 1 { line[rx.start] } else { reduce(&line[rx.clone()], agg) };
                }
                return;
            }
            let mut acc = vec![Acc::EMPTY; w];
            for y in ry {
                let line = &src[y * self.nx..][..self.nx];
                for (a, rx) in acc.iter_mut().zip(&xs) {
                    for &x in &line[rx.clone()] {
                        a.add(x);
                    }
                }
            }
            for (o, a) in out.iter_mut().zip(&acc) {
                *o = a.get(agg);
            }
        });
        Raster { w, h, rect: r, vals }
    }

    /// Wahr, wenn die Datei mehr Auflösung hergibt als die Übersicht.
    pub fn needs_detail(&self, r: Rect, w: usize, h: usize) -> bool {
        let (r, w, h) = if self.layout.flipped() { (r.swap(), h, w) } else { (r, w, h) };
        let dense = match &self.layout.form {
            Form::Cloud(_) => return false,
            Form::Rows { order, .. } => order.dense,
            Form::Plain => false,
        };
        let finer = |span: f64, n: usize, f: f64, any: bool| (any || f > 1.0) && span / (n as f64) < f * 0.75;
        finer(r.y1 - r.y0, h, self.fy, dense) || finer(r.x1 - r.x0, w, self.fx, false)
    }

    /// Rastert einen Ausschnitt in voller Auflösung direkt aus der Datei.
    pub fn detail(&self, v: &View, r: Rect, w: usize, h: usize, agg: Agg, p: &Progress) -> Option<Raster> {
        match &self.layout.form {
            Form::Cloud(_) => None,
            Form::Plain => detail(v, &self.spec, None, r, w, h, agg, p),
            Form::Rows { order, flip: false } => detail(v, &self.spec, Some((order, self.layout.size[1])), r, w, h, agg, p),
            Form::Rows { order, flip: true } => {
                Some(detail(v, &self.spec, Some((order, self.layout.size[0])), r.swap(), h, w, agg, p)?.transpose())
            }
        }
    }
}

fn reduce(v: &[f32], agg: Agg) -> f32 {
    let mut a = Acc::EMPTY;
    v.iter().for_each(|&x| a.add(x));
    a.get(agg)
}

#[allow(clippy::too_many_arguments)]
fn detail(v: &View, s: &GridSpec, order: Option<(&Order, f64)>, r: Rect, w: usize, h: usize, agg: Agg, p: &Progress) -> Option<Raster> {
    let total = order.map_or(v.n_data_rows(), |o| o.1 as u64);
    let cols = s.cols.len();
    let clamp = |x: f64, n: f64| x.max(0.0).min(n);
    let (ya, yb) = (clamp(r.y0, total as f64).floor() as u64, clamp(r.y1, total as f64).ceil() as u64);
    // Nie mehr Zellen als Quellwerte: sonst entstünden Lücken statt Flächen.
    // Zeilen mit eigener Position sind dagegen beliebig dicht, Lücken schließt `pick`.
    let h = if order.is_some() { h.max(1) } else { h.min((yb - ya).max(1) as usize) };
    let w = w.min((clamp(r.x1, cols as f64).ceil() - clamp(r.x0, cols as f64).floor()).max(1.0) as usize);
    let rect = Rect {
        x0: clamp(r.x0, cols as f64).floor(),
        x1: clamp(r.x1, cols as f64).ceil().max(1.0),
        y0: order.map_or(ya as f64, |o| clamp(r.y0, o.1)),
        y1: order.map_or(yb.max(ya + 1) as f64, |o| clamp(r.y1, o.1)),
    };
    let sub = GridSpec { cols: s.cols.start + rect.x0 as usize..s.cols.start + rect.x1 as usize, ..s.clone() };
    let sw = sub.cols.len();
    let rows = yb - ya;
    let mut vals = vec![f32::NAN; w * h];
    vals.par_chunks_mut(w).enumerate().for_each_init(
        || (vec![0f32; sw], vec![Acc::EMPTY; w]),
        |(buf, acc), (j, out)| {
            if p.cancelled() {
                return;
            }
            acc.fill(Acc::EMPTY);
            let mut read = |row, src, line: &[u8]| {
                read_row(v, &sub, row, src, line, buf);
                for (i, &x) in buf.iter().enumerate() {
                    acc[i * w / sw].add(x);
                }
            };
            if let Some((order, _)) = order {
                let at = |j: usize| rect.y0 + (rect.y1 - rect.y0) * j as f64 / h as f64;
                order.visit(v, order.pick(at(j), at(j + 1)), read);
            } else {
                let a = ya + rows * j as u64 / h as u64;
                let b = (ya + rows * (j as u64 + 1) / h as u64).min(total);
                v.for_rows(v.fmt.data_start + a..v.fmt.data_start + b, &mut read);
            }
            for (o, a) in out.iter_mut().zip(acc.iter()) {
                *o = a.get(agg);
            }
        },
    );
    (!p.cancelled()).then_some(Raster { w, h, rect, vals })
}
