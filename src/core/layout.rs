//! Ordnet Tabellenwerte den Koordinaten X und Y von Heatmap und 3D zu.
//!
//! Vier Fälle, je nachdem, welche Achse aus einer Spalte kommt:
//! * keine: X = Nummer der Z-Spalte, Y = Zeilennummer
//! * nur Y: X = Nummer der Z-Spalte, Y = Spaltenwert (Linienscanner mit Weggeber)
//! * nur X: gedreht, X = Spaltenwert, Y = Nummer der Z-Spalte
//! * beide: jede Zeile liegt am Punkt (X, Y); weitere Z-Spalten folgen in X im Abstand `dx`
//!
//! Gerechnet wird in Rastereinheiten: Achsenwert = `origin` + Einheit · `step`.

use super::detect::Kind;
use super::grid::GridSpec;
use super::job::Progress;
use super::view::{Axis, RowSrc, View};
use rayon::prelude::*;
use std::ops::Range;

/// Zeilen, sortiert nach ihrer Position auf der Achse.
pub struct Order {
    pub pos: Vec<f64>,
    /// Datenzeile je Rang; `None`, wenn die Datei schon passend sortiert ist.
    rows: Option<Vec<u32>>,
    /// So weit reicht eine Zeile in Lücken hinein.
    reach: f64,
    /// Stellenweise dichter als eine Zeile je Rastereinheit.
    pub dense: bool,
}

pub struct Cloud {
    pub order: Order,
    /// X-Position je Datenzeile in Rastereinheiten
    pub xs: Vec<f32>,
    /// Z je Datenzeile, wenn es nur eine Z-Spalte gibt
    pub zs: Option<Vec<f32>>,
    /// Abstand der Z-Spalten in Rastereinheiten
    pub dx: f64,
    /// Punkte liegen nicht auf einem Gitter: kleine Lücken aus Nachbarn füllen.
    pub scattered: bool,
}

pub enum Form {
    Plain,
    Rows { order: Order, flip: bool },
    Cloud(Cloud),
}

pub struct Layout {
    pub origin: [f64; 2],
    pub step: [f64; 2],
    /// Ausdehnung in Rastereinheiten
    pub size: [f64; 2],
    /// Beschriftung und Typ, wenn die Achse aus einer Spalte kommt
    pub names: [Option<(String, Kind)>; 2],
    pub form: Form,
}

/// Regelmäßige Teilung durch die vorkommenden Werte.
struct Span {
    min: f64,
    max: f64,
    distinct: usize,
}

impl Span {
    fn of(sorted: &[f64]) -> Self {
        let (min, max) = (sorted[0], sorted[sorted.len() - 1]);
        // Rundungsreste zählen nicht als eigener Wert.
        let eps = (max - min) * 1e-9;
        Self { min, max, distinct: 1 + sorted.par_windows(2).filter(|w| w[1] - w[0] > eps).count() }
    }

    /// Anfang und Breite von `n` Zellen, deren äußere Mitten auf den Randwerten liegen.
    fn cells(&self, n: usize) -> (f64, f64) {
        let d = if n > 1 && self.max > self.min { (self.max - self.min) / (n - 1) as f64 } else { 1.0 };
        (self.min - d / 2.0, d)
    }
}

impl Order {
    /// Sortiert endliche Werte; `None`, wenn keine vorhanden sind.
    fn new(vals: Vec<f64>) -> Option<Self> {
        let sorted = vals.iter().all(|v| v.is_finite()) && vals.windows(2).all(|w| w[0] <= w[1]);
        let (pos, rows) = if sorted {
            (vals, None)
        } else {
            let mut v: Vec<(f64, u32)> =
                vals.into_iter().enumerate().filter(|(_, v)| v.is_finite()).map(|(i, v)| (v, i as u32)).collect();
            v.par_sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            (v.iter().map(|v| v.0).collect(), Some(v.iter().map(|v| v.1).collect()))
        };
        (!pos.is_empty()).then_some(Self { pos, rows, reach: 0.0, dense: false })
    }

    /// Rechnet auf Rastereinheiten um.
    fn scale(&mut self, origin: f64, step: f64) {
        self.pos.par_iter_mut().for_each(|p| *p = (*p - origin) / step);
        let every = (self.pos.len() / 100_000).max(1);
        let mut gaps: Vec<f64> = self.pos.windows(2).step_by(every).map(|w| w[1] - w[0]).filter(|g| *g > 1e-6).collect();
        gaps.sort_unstable_by(f64::total_cmp);
        let q = |f: f64| gaps.get((gaps.len() as f64 * f) as usize).copied().unwrap_or(1.0);
        self.reach = (q(0.9) * 0.75).max(0.75);
        self.dense = q(0.1) < 0.6;
    }

    pub fn len(&self) -> usize {
        self.pos.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pos.is_empty()
    }

    pub fn row(&self, rank: usize) -> u64 {
        self.rows.as_ref().map_or(rank as u64, |r| r[rank] as u64)
    }

    /// Ränge im Bereich `a..b`.
    pub fn within(&self, a: f64, b: f64) -> Range<usize> {
        self.pos.partition_point(|p| *p < a)..self.pos.partition_point(|p| *p < b)
    }

    /// Wie `within`; ohne Treffer die nächste Zeile, sofern sie nah genug liegt.
    pub fn pick(&self, a: f64, b: f64) -> Range<usize> {
        let r = self.within(a, b);
        if !r.is_empty() {
            return r;
        }
        let c = (a + b) / 2.0;
        let near = [r.start.checked_sub(1), Some(r.start).filter(|&i| i < self.len())];
        let best = near.into_iter().flatten().min_by(|&i, &j| (self.pos[i] - c).abs().total_cmp(&(self.pos[j] - c).abs()));
        best.filter(|&i| (self.pos[i] - c).abs() <= self.reach).map_or(0..0, |i| i..i + 1)
    }

    /// Liest die Zeilen der Ränge, möglichst am Stück.
    pub fn visit(&self, v: &View, ranks: Range<usize>, mut f: impl FnMut(u64, RowSrc, &[u8])) {
        let (first, total) = (v.fmt.data_start, v.n_data_rows());
        let Some(rows) = &self.rows else {
            let (a, b) = ((ranks.start as u64).min(total), (ranks.end as u64).min(total));
            return v.for_rows(first + a..first + b, f);
        };
        let mut list = rows[ranks].to_vec();
        list.retain(|r| (*r as u64) < total);
        list.sort_unstable();
        for run in list.chunk_by(|a, b| a + 1 == *b) {
            let a = first + run[0] as u64;
            v.for_rows(a..a + run.len() as u64, &mut f);
        }
    }
}

impl Layout {
    pub fn new(v: &View, s: &GridSpec, p: &Progress) -> Option<Result<Self, String>> {
        let (cols, rows) = (s.cols.len(), v.n_data_rows());
        let plain = [cols as f64, rows as f64];
        let lost = || Some(Err("Eine Achsenspalte gibt es nicht mehr.".to_owned()));
        let name = |a: Axis| if a == Axis::Row { Some(None) } else { v.axis_info(a).map(Some) };
        let (Some(nx), Some(ny)) = (name(s.x), name(s.y)) else { return lost() };
        let empty = |n: &Option<(String, Kind)>| {
            let n = n.as_ref().map_or("", |n| &n.0);
            Some(Err(format!("„{n}“ enthält keine verwertbaren Werte. Passt der Spaltentyp?")))
        };
        let flat = |n: &Option<(String, Kind)>| {
            let n = n.as_ref().map_or("", |n| &n.0);
            Some(Err(format!("„{n}“ hat überall denselben Wert.")))
        };
        let names = [nx, ny];
        match (s.x, s.y) {
            (Axis::Row, Axis::Row) => {
                Some(Ok(Self { origin: [0.0; 2], step: [1.0; 2], size: plain, names, form: Form::Plain }))
            }
            (Axis::Row, a) | (a, Axis::Row) => {
                let flip = s.y == Axis::Row;
                let k = if flip { 0 } else { 1 };
                let Some(mut order) = Order::new(v.axis_values(&[a], p)?.pop()?) else { return empty(&names[k]) };
                let span = Span::of(&order.pos);
                if span.distinct < 2 {
                    return flat(&names[k]);
                }
                let (o, d) = span.cells(span.distinct);
                order.scale(o, d);
                let (mut origin, mut step, mut size) = ([0.0; 2], [1.0; 2], [cols as f64; 2]);
                (origin[k], step[k], size[k]) = (o, d, span.distinct as f64);
                Some(Ok(Self { origin, step, size, names, form: Form::Rows { order, flip } }))
            }
            (ax, ay) => {
                let single = cols == 1;
                let mut want = vec![ax, ay];
                if single {
                    want.push(Axis::Col(v.col_src(s.cols.start)));
                }
                let mut vals = v.axis_values(&want, p)?.into_iter();
                let (mut xs, mut ys, zs) = (vals.next()?, vals.next()?, vals.next());
                // Nur Zeilen mit beiden Koordinaten zählen.
                xs.par_iter_mut().zip(&mut ys).for_each(|(x, y)| {
                    if !x.is_finite() || !y.is_finite() {
                        (*x, *y) = (f64::NAN, f64::NAN);
                    }
                });
                let mut sorted: Vec<f64> = xs.iter().copied().filter(|x| x.is_finite()).collect();
                if sorted.is_empty() {
                    return empty(&names[0]);
                }
                sorted.par_sort_unstable_by(f64::total_cmp);
                let mut sx = Span::of(&sorted);
                let n = sorted.len();
                let mut order = Order::new(ys)?;
                let sy = Span::of(&order.pos);
                if sy.distinct < 2 {
                    return flat(&names[1]);
                }
                if single && sx.distinct < 2 {
                    return flat(&names[0]);
                }
                let (gx, gy, scattered) = if single {
                    grid_size(n, sx.distinct, sy.distinct)
                } else {
                    // Profile mit wechselndem Versatz: Punktabstand des Profils bestimmt X.
                    sx.max += (cols - 1) as f64 * s.dx;
                    let gx = (((sx.max - sx.min) / s.dx).round() as usize + 1).clamp(2, 1 << 20);
                    (gx, sy.distinct.min((n * cols).div_ceil(gx)).max(2), true)
                };
                let ((ox, dx), (oy, dy)) = (sx.cells(gx), sy.cells(gy));
                order.scale(oy, dy);
                let xs = xs.par_iter().map(|x| ((x - ox) / dx) as f32).collect();
                let zs = zs.map(|z| z.par_iter().map(|z| *z as f32).collect());
                let form = Form::Cloud(Cloud { order, xs, zs, dx: s.dx / dx, scattered });
                Some(Ok(Self { origin: [ox, oy], step: [dx, dy], size: [gx as f64, gy as f64], names, form }))
            }
        }
    }

    /// X und Y sind gegenüber der Tabelle vertauscht.
    pub fn flipped(&self) -> bool {
        matches!(self.form, Form::Rows { flip: true, .. })
    }

    /// Datenzeile unter einer Position auf der Zeilenachse; `None` bei Punktwolken und Lücken.
    pub fn file_row(&self, at: f64) -> Option<u64> {
        match &self.form {
            Form::Plain => (at >= 0.0 && at < self.size[1]).then_some(at as u64),
            Form::Rows { order, .. } => {
                let r = order.pick(at, at);
                (!r.is_empty()).then(|| order.row(r.start))
            }
            Form::Cloud(_) => None,
        }
    }
}

/// Zellenzahl für `n` Einzelpunkte mit `dx` × `dy` verschiedenen Koordinaten.
fn grid_size(n: usize, dx: usize, dy: usize) -> (usize, usize, bool) {
    if dx.saturating_mul(dy) <= n.saturating_mul(4) {
        return (dx, dy, false); // vollständiges oder lückenhaftes Gitter
    }
    if dx * dx <= n {
        (dx, (n / dx).clamp(2, dy), true)
    } else if dy * dy <= n {
        ((n / dy).clamp(2, dx), dy, true)
    } else {
        let s = ((n as f64 / 2.0).sqrt() as usize).max(2);
        (s.min(dx), s.min(dy), true)
    }
}

/// Sucht zusammengehörige Z-Spalten (P0, P1, …) sowie Spalten namens X und Y.
pub fn guess(v: &View) -> GridSpec {
    let n = v.n_cols();
    let number = |c: usize| v.kind(c) == Kind::Number;
    let named = |c: usize| if v.fmt.header_row.is_some() { v.col_name(c) } else { Default::default() };
    let split = |s: &str| -> Option<(String, u64)> {
        let s = s.split(['[', '(']).next().unwrap_or("").trim();
        let digits = s.bytes().rev().take_while(u8::is_ascii_digit).count();
        Some((s[..s.len() - digits].to_owned(), s[s.len() - digits..].parse().ok()?))
    };
    // Längste Folge gleich benannter, fortlaufend nummerierter Spalten
    let (mut run, mut best) = (0..0, 0..0);
    let mut last: Option<(String, u64)> = None;
    for c in 0..n {
        let k = split(&named(c));
        let joins = matches!((&last, &k), (Some(a), Some(b)) if a.0 == b.0 && b.1 > a.1);
        run = if joins { run.start..c + 1 } else { c..c + 1 };
        if run.len() > best.len() {
            best = run.clone();
        }
        last = k;
    }
    let is = |c: usize, want: &str| {
        let t = named(c).to_lowercase();
        let t = t.split(['[', '(']).next().unwrap_or("").trim();
        t == want || ["achse", "pos", "position", "wert"].iter().any(|s| [" ", "-", "_", ""].iter().any(|d| t == format!("{want}{d}{s}")))
    };
    let find = |w: &str| (0..n.min(200)).find(|&c| is(c, w) && number(c));
    let (mut x, mut y, z) = (find("x"), find("y"), find("z"));
    let cols = if best.len() >= 8 && number(best.start) {
        best
    } else if let (Some(_), Some(_), Some(z)) = (x, y, z) {
        z..z + 1
    } else {
        // Nicht numerische Randspalten (Zeitstempel) gehören nicht zum Profil.
        let a = (0..n.min(50)).find(|&c| number(c)).unwrap_or(0);
        let b = (n.saturating_sub(50)..n).rev().find(|&c| number(c)).map_or(n, |c| c + 1);
        a..b.max(a + 1).min(n.max(1))
    };
    // Achsen mitten in den Z-Spalten wären ein Widerspruch.
    for a in [&mut x, &mut y] {
        *a = a.filter(|c| !cols.contains(c));
    }
    let axis = |c: Option<usize>| c.map_or(Axis::Row, |c| Axis::Col(v.col_src(c)));
    GridSpec { x: axis(x), y: axis(y), ..GridSpec::new(cols) }
}
