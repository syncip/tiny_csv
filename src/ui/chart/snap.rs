//! Einrasten beim Verschieben: an Messpunkten, Kurvenenden und markanten Formen.

use super::{Chart, Form, Lock, Series, thin};
use crate::ui::kit;
use eframe::egui::{self, Pos2, Ui, vec2};
use egui_plot::{PlotPoint, PlotTransform};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SnapOpts {
    pub on: bool,
    /// Der gegriffene Messpunkt rastet an den Messpunkten der anderen Kurven ein.
    pub points: bool,
    /// Erster und letzter Punkt
    pub ends: bool,
    /// Spitzen, Täler und Knicke
    pub shape: bool,
    /// Fangweite in Bildpunkten
    pub reach: f32,
    /// So ähnlich müssen zwei Formen sein, 0 bis 1.
    pub like: f32,
    /// Kleinere Zacken zählen als Rauschen, in Bildpunkten.
    pub jag: f32,
}

impl Default for SnapOpts {
    fn default() -> Self {
        Self { on: true, points: true, ends: true, shape: true, reach: 16.0, like: 0.85, jag: 5.0 }
    }
}

impl SnapOpts {
    pub fn ui(&mut self, ui: &mut Ui) {
        ui.set_width(310.0);
        kit::check_row(ui, &mut self.on, "Beim Verschieben einrasten", "Gezogene Kurven springen auf passende Stellen der anderen Kurven. Ausgeschaltet bewegen sie sich frei.");
        ui.separator();
        ui.add_enabled_ui(self.on, |ui| {
            let what = [
                (
                    &mut self.points,
                    "Messpunkte",
                    "Der Punkt, an dem du die Kurve greifst, rastet auf Punkten der anderen Kurven ein. Gilt, wenn Messpunkte zu sehen sind.",
                ),
                (&mut self.ends, "Anfang und Ende", "Erster und letzter Punkt einer Kurve rasten an Anfang oder Ende der anderen ein."),
                (&mut self.shape, "Spitzen, Täler und Knicke", "Rastet ein, wenn zwei markante Stellen ähnlich aussehen."),
            ];
            for (v, text, hint) in what {
                kit::check_row(ui, v, text, hint);
            }
            ui.add_space(4.0);
            let mut slide = |label: &str, hint: &str, v: &mut f32, range: std::ops::RangeInclusive<f32>, unit: &str| {
                kit::prop_w(ui, 120.0, label, hint, |ui| {
                    ui.spacing_mut().slider_width = 100.0;
                    ui.visuals_mut().widgets.inactive.bg_fill = kit::of(ui).line;
                    ui.add(egui::Slider::new(v, range).fixed_decimals(0).suffix(unit));
                });
            };
            slide("Fangweite", "Größer: rastet schon aus größerer Entfernung ein", &mut self.reach, 4.0..=60.0, " px");
            if self.shape {
                let mut like = self.like * 100.0;
                slide("Ähnlichkeit", "Kleiner: auch verschieden geformte Spitzen und Knicke finden sich", &mut like, 0.0..=99.0, " %");
                self.like = like.round() / 100.0;
                slide("Kleinste Zacke", "Größer: Rauschen stört weniger. Kleiner: auch kleine Spitzen zählen", &mut self.jag, 1.0..=30.0, " px");
            }
        });
        ui.separator();
        kit::note(ui, "Mit gedrückter Alt-Taste ziehst du kurz ohne Einrasten.");
        let basic = Self { on: self.on, ..Self::default() };
        if ui.add_enabled(*self != basic, egui::Button::new("Standardwerte")).clicked() {
            *self = basic;
        }
    }
}

/// Markanter Punkt einer gezeichneten Linie: Spitze, Tal oder Knick.
struct Feature {
    at: [f64; 2],
    /// Richtung davor und danach am Bildschirm
    dir: [egui::Vec2; 2],
}

fn screen(t: &PlotTransform, q: [f64; 2]) -> Pos2 {
    t.position_from_point(&PlotPoint::new(q[0], q[1]))
}

/// Vereinfacht die Linie auf wenige Strecken (Douglas-Peucker) und nimmt deren deutliche Ecken.
/// Rauschen unter der Toleranz fällt dabei weg.
fn features(parts: &[Vec<[f64; 2]>], t: &PlotTransform, tolerance: f32) -> Vec<Feature> {
    let mut out = vec![];
    for part in parts {
        let p: Vec<Pos2> = part.iter().map(|q| screen(t, *q)).collect();
        if p.len() < 3 {
            continue;
        }
        let mut keep = vec![0, p.len() - 1];
        let mut todo = vec![(0, p.len() - 1)];
        while let Some((a, b)) = todo.pop() {
            let ab = p[b] - p[a];
            let off = |i: usize| {
                let v = p[i] - p[a];
                let f = if ab.length_sq() > 0.0 { (v.dot(ab) / ab.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
                (v - ab * f).length()
            };
            let far = (a + 1..b).map(|i| (off(i), i)).max_by(|x, y| x.0.total_cmp(&y.0));
            if let Some((_, i)) = far.filter(|f| f.0 > tolerance) {
                keep.push(i);
                todo.extend([(a, i), (i, b)]);
            }
        }
        keep.sort();
        let least = 1.6 * tolerance;
        for w in keep.windows(3) {
            let (a, mut i, b) = (w[0], w[1], w[2]);
            let (before, after) = (p[i] - p[a], p[b] - p[i]);
            if before.length() < least || after.length() < least {
                continue;
            }
            let dir = [before.normalized(), after.normalized()];
            if dir[0].dot(dir[1]) > 0.9 {
                continue;
            }
            // Bei runden Spitzen und Tälern zählt der wahre Scheitel.
            if before.y * after.y < 0.0 {
                let up = before.y < 0.0;
                i = (a..=b).min_by(|&x, &y| if up { p[x].y.total_cmp(&p[y].y) } else { p[y].y.total_cmp(&p[x].y) }).unwrap();
            }
            out.push(Feature { at: part[i], dir });
        }
    }
    out
}

/// Gefundener Einrastpunkt
pub(super) struct Hit {
    /// Korrektur der freien Lage
    pub by: [f64; 2],
    pub at: [f64; 2],
}

impl Chart {
    /// Sucht zur frei gezogenen Kurve `i` die nächste passende Stelle einer anderen Kurve.
    /// `by`: Abstand der freien Lage von der gezeichneten, `pin`: gegriffener Messpunkt ohne Verschiebung.
    pub(super) fn snap(&self, group: &[usize], i: usize, t: &PlotTransform, by: [f64; 2], pin: Option<[f64; 2]>) -> Option<Hit> {
        let o = &self.snap;
        let px = t.dpos_dvalue();
        let mut best: Option<(f32, Hit)> = None;
        // Abstand am Bildschirm, falls `b` in Fangweite von `a` liegt
        let far = |a: [f64; 2], b: [f64; 2]| -> Option<(f32, [f64; 2])> {
            let gap = [b[0] - a[0] - by[0], b[1] - a[1] - by[1]];
            let d = vec2((gap[0] * px[0]) as f32, (gap[1] * px[1]) as f32);
            let far = match self.lock {
                Lock::Free => d.length(),
                Lock::X if d.y.abs() < 120.0 => d.x.abs(),
                Lock::Y if d.x.abs() < 120.0 => d.y.abs(),
                _ => return None,
            };
            (far < o.reach && t.frame().contains(screen(t, b))).then_some((far, gap))
        };
        // Der bewusst gegriffene Punkt geht vor, dann Enden, dann Formen; innerhalb einer Art zählt die Nähe.
        let rank = |k: u8, d: f32| f32::from(k) * 2.0 * o.reach + d;
        let mut offer = |score: f32, by: [f64; 2], at: [f64; 2]| {
            if best.as_ref().is_none_or(|b| score < b.0) {
                best = Some((score, Hit { by, at }));
            }
        };
        let me = &self.series[i];
        let others: Vec<&Series> = group.iter().filter(|k| **k != i).map(|&k| &self.series[k]).filter(|s| !self.tied(me, s)).collect();

        if let Some(p) = pin.filter(|_| o.points && self.dotted()) {
            let a = [me.map[0].to(p[0]), me.map[1].to(p[1])];
            let dots = || others.iter().filter_map(|s| s.geo.as_ref()).flat_map(|g| g.1.iter().flatten().copied());
            if let Some(((d, gap), b)) = dots().filter_map(|b| Some((far(a, b)?, b))).min_by(|p, q| p.0.0.total_cmp(&q.0.0)) {
                // In einer dichten Punktwolke liegt immer etwas in der Nähe. Dort gehen Enden und Formen vor.
                let at = screen(t, b);
                let crowd = dots().filter(|q| (screen(t, *q) - at).length() < 7.0).take(3).count() > 2;
                offer(rank(if crowd { 3 } else { 0 }, d), gap, b);
            }
        }
        if o.ends {
            for a in me.ends() {
                for b in others.iter().flat_map(|s| s.ends()) {
                    if let Some((d, gap)) = far(a, b) {
                        offer(rank(1, d), gap, b);
                    }
                }
            }
        }
        if o.shape {
            let find = |s: &Series| s.outline(t, self.form).map_or(vec![], |g| features(&g, t, o.jag));
            let mine = find(me);
            let theirs: Vec<Feature> = if mine.is_empty() { vec![] } else { others.iter().flat_map(|s| find(s)).collect() };
            for (a, b) in mine.iter().flat_map(|a| theirs.iter().map(move |b| (a, b))) {
                // Ähnlich heißt: Die Kurve kommt und geht in fast derselben Richtung.
                let like = a.dir[0].dot(b.dir[0]).min(a.dir[1].dot(b.dir[1]));
                if like < o.like {
                    continue;
                }
                if let Some((d, gap)) = far(a.at, b.at) {
                    offer(rank(2, d + 10.0 * (1.0 - like)), gap, b.at);
                }
            }
        }
        best.map(|b| b.1)
    }

    /// Sind einzelne Messpunkte zu sehen?
    fn dotted(&self) -> bool {
        self.form == Form::Scatter || (self.markers && self.form == Form::Line)
    }

    /// Kurve, die dem Zeiger am nächsten liegt, und ihr nächster gezeichneter Punkt ohne Verschiebung.
    pub(super) fn nearest(&self, group: &[usize], t: &PlotTransform, p: Pos2) -> Option<(u64, [f64; 2])> {
        self.nearest_at(group, t, p).map(|d| (d.1, d.2))
    }

    /// Wie `nearest`, dazu der Abstand in Bildpunkten
    pub(super) fn nearest_at(&self, group: &[usize], t: &PlotTransform, p: Pos2) -> Option<(f32, u64, [f64; 2])> {
        let lines = self.form != Form::Scatter;
        let dist = |s: &Series| -> Option<(f32, u64, [f64; 2])> {
            let (_, geo) = s.geo.as_ref()?;
            let (mut best, mut dot) = (f32::INFINITY, (f32::INFINITY, [0.0; 2]));
            for part in geo.iter() {
                let mut last: Option<Pos2> = None;
                for q in part {
                    let b = screen(t, *q);
                    let d = (b - p).length();
                    if d < dot.0 {
                        dot = (d, [s.map[0].from(q[0]), s.map[1].from(q[1])]);
                    }
                    if let Some(a) = last.filter(|_| lines) {
                        let ab = b - a;
                        let f = if ab.length_sq() > 0.0 { ((p - a).dot(ab) / ab.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
                        best = best.min((a + ab * f - p).length());
                    }
                    last = Some(b);
                }
            }
            let d = best.min(dot.0);
            d.is_finite().then_some((d, s.id, dot.1))
        };
        group.iter().filter_map(|&i| dist(&self.series[i])).min_by(|a, b| a.0.total_cmp(&b.0))
    }
}

impl Series {
    /// Erster und letzter gültiger Punkt, mit Verschiebung
    fn ends(&self) -> Vec<[f64; 2]> {
        let Some(c) = &self.curve else { return vec![] };
        let ok = |i: &usize| c.x[*i].is_finite() && c.y[*i].is_finite();
        let n = c.x.len().min(c.y.len());
        [(0..n).find(ok), (0..n).rev().find(ok)].into_iter().flatten().map(|i| [self.map[0].to(c.x[i]), self.map[1].to(c.y[i])]).collect()
    }

    /// Verlauf als Linienzug, auch wenn Punkte oder Balken gezeichnet sind.
    fn outline(&self, t: &PlotTransform, form: Form) -> Option<Arc<Vec<Vec<[f64; 2]>>>> {
        if form == Form::Line {
            return self.geo.as_ref().map(|g| g.1.clone());
        }
        // Eine Punktwolke ohne Reihenfolge hat keinen Verlauf.
        let c = self.curve.as_ref().filter(|c| c.sorted)?;
        let (lo, hi) = (t.bounds().min(), t.bounds().max());
        Some(Arc::new(thin(c, [lo[0], hi[0], lo[1], hi[1]], self.map, t.frame().size(), Form::Line)))
    }
}
