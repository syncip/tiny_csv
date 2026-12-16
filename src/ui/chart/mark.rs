//! Messwerte im Diagramm markieren, über mehrere Kurven und Dateien hinweg: um sie zu messen
//! (Kennwerte und Ausgleichskurven) oder um sie in der Tabelle zu löschen.

use super::{Chart, Col, Curve, Series, fmt_num};
use crate::core::job::{Job, Poll};
use crate::core::view::ColSrc;
use crate::stats::{Model, Regression, Summary, regression, summary};
use crate::ui::{app::thousands, colors, icons, kit};
use eframe::egui::{self, Align2, Color32, FontId, Key, Mesh, Pos2, Rect, RichText, Shape, Stroke, StrokeKind, Ui, vec2};
use egui_plot::{PlotPoint, PlotTransform};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Größter Abstand eines Klicks vom Messpunkt in Bildpunkten
const REACH: f32 = 24.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Measure,
    Erase,
}

/// Was die Anwendung mit den markierten Werten tun soll
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Erase {
    Values,
    Rows,
    Undo,
}

/// Was beim Messen ins Diagramm gezeichnet wird
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MeasureOpts {
    /// In der Reihenfolge von `Model::ALL`
    pub models: [bool; 4],
    pub mean: bool,
    pub std: bool,
    pub extremes: bool,
    /// Gleichungen neben die Kurven schreiben
    pub text: bool,
    /// Polynom höheren Grades, Potenz und Logarithmus
    pub poly: bool,
    pub degree: u8,
    pub power: bool,
    pub log: bool,
}

impl Default for MeasureOpts {
    fn default() -> Self {
        Self { models: [false; 4], mean: true, std: false, extremes: true, text: true, poly: false, degree: 4, power: false, log: false }
    }
}

impl MeasureOpts {
    /// Gewählte Ausgleichskurven in fester Reihenfolge
    pub fn chosen(&self) -> Vec<Model> {
        let mut v: Vec<Model> = Model::ALL.iter().zip(self.models).filter(|m| m.1).map(|m| m.0.0).collect();
        if self.poly {
            let d = self.degree.clamp(2, crate::stats::MOST_DEGREE);
            // Grad 2 und 3 gibt es schon als eigene Wahl.
            let m = match d {
                2 => Model::Quadratic,
                3 => Model::Cubic,
                n => Model::Poly(n),
            };
            if !v.contains(&m) {
                v.insert(v.iter().position(|m| *m == Model::Exponential).unwrap_or(v.len()), m);
            }
        }
        v.extend(self.power.then_some(Model::Power));
        v.extend(self.log.then_some(Model::Log));
        v
    }
}

/// Markierte Messwerte einer Kurve. Die Nummern gelten nur für genau diese Daten.
struct Set {
    raw: (Col, Col),
    /// Aufsteigend
    at: Arc<Vec<u32>>,
}

/// Wofür ein Ergebnis gilt: Kurve, Auswahl, Verschiebung und gewünschte Ausgleichskurven
#[derive(Clone)]
struct Basis {
    curve: Arc<Curve>,
    at: Option<Arc<Vec<u32>>>,
    shift: [f64; 2],
    models: Vec<Model>,
}

impl PartialEq for Basis {
    fn eq(&self, o: &Self) -> bool {
        let same = match (&self.at, &o.at) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        same && Arc::ptr_eq(&self.curve, &o.curve) && self.shift == o.shift && self.models == o.models
    }
}

struct Measured {
    stats: Summary,
    /// Erster und letzter Punkt in der Reihenfolge der Datei
    ends: [[f64; 2]; 2],
    fits: Vec<(String, Result<Regression, String>)>,
}

impl Basis {
    fn measure(&self) -> Option<Measured> {
        let c = &self.curve;
        let point = |i: usize| [c.x[i] + self.shift[0], c.y[i] + self.shift[1]];
        let n = c.x.len().min(c.y.len());
        let mut p: Vec<[f64; 2]> = match &self.at {
            Some(at) => at.iter().map(|i| *i as usize).filter(|i| *i < n).map(point).collect(),
            None => (0..n).map(point).collect(),
        };
        p.retain(|p| p[0].is_finite() && p[1].is_finite());
        let fits = self.models.iter().map(|m| (m.name(), regression(&p, *m))).collect();
        Some(Measured { stats: summary(&p)?, ends: [*p.first()?, *p.last()?], fits })
    }
}

/// Wofür die Lage der gezeichneten Marken gilt: Kurve, Auswahl und Ausschnitt
type DotKey = (usize, usize, [u64; 4], [u32; 4], [u64; 4]);

pub(super) struct Marks {
    pub tool: Tool,
    /// Nur diese Kurve, sonst alle sichtbaren
    only: Option<u64>,
    sets: HashMap<u64, Set>,
    /// Ecke, an der der Rahmen begonnen hat
    from: Option<[f64; 2]>,
    missed: bool,
    found: HashMap<u64, (Basis, Option<Arc<Measured>>)>,
    jobs: HashMap<u64, (Basis, Job<Option<Measured>>)>,
    dots: HashMap<u64, (DotKey, Arc<Vec<Pos2>>)>,
}

impl Marks {
    fn new(tool: Tool) -> Self {
        let (sets, found, jobs, dots) = Default::default();
        Self { tool, only: None, sets, from: None, missed: false, found, jobs, dots }
    }

    fn count(&self) -> usize {
        self.sets.values().map(|s| s.at.len()).sum()
    }
}

/// Vereinigt zwei aufsteigende Listen oder nimmt `new` aus `old` heraus.
fn merge(old: &[u32], new: &[u32], remove: bool) -> Vec<u32> {
    if remove {
        return old.iter().filter(|i| new.binary_search(i).is_err()).copied().collect();
    }
    let mut v = [old, new].concat();
    v.sort_unstable();
    v.dedup();
    v
}

impl Series {
    fn plot_at(&self, x: f64, y: f64) -> PlotPoint {
        PlotPoint::new(self.map[0].to(x), self.map[1].to(y))
    }

    /// Nummern der Messwerte, deren Lage im Diagramm zwischen `a` und `b` liegt
    fn inside(&self, a: [f64; 2], b: [f64; 2]) -> Vec<u32> {
        let Some(c) = &self.curve else { return vec![] };
        let span = |k: usize| {
            let (p, q) = (self.map[k].from(a[k]), self.map[k].from(b[k]));
            (p.min(q), p.max(q))
        };
        let ((x0, x1), (y0, y1)) = (span(0), span(1));
        let n = c.x.len().min(c.y.len());
        let range = if c.sorted { c.x.partition_point(|x| *x < x0)..c.x.partition_point(|x| *x <= x1).min(n) } else { 0..n };
        range.filter(|&i| c.x[i] >= x0 && c.x[i] <= x1 && c.y[i] >= y0 && c.y[i] <= y1).map(|i| i as u32).collect()
    }

    /// Messwert, der `p` am Bildschirm am nächsten liegt, und sein Abstand
    fn closest(&self, t: &PlotTransform, p: Pos2) -> Option<(f32, u32)> {
        let corner = |d: f32| {
            let v = t.value_from_position(p + vec2(d, d));
            [v.x, v.y]
        };
        let c = self.curve.as_ref()?;
        let near = self.inside(corner(-REACH), corner(REACH)).into_iter().map(|i| {
            let at = t.position_from_point(&self.plot_at(c.x[i as usize], c.y[i as usize]));
            ((at - p).length(), i)
        });
        near.filter(|n| n.0 <= REACH).min_by(|a, b| a.0.total_cmp(&b.0))
    }
}

impl Chart {
    pub fn tool(&self) -> Option<Tool> {
        self.marks.as_ref().map(|m| m.tool)
    }

    /// Schaltet ein Werkzeug ein oder aus. Die Auswahl bleibt beim Wechsel zwischen beiden stehen.
    pub fn set_tool(&mut self, tool: Option<Tool>) {
        let Some(tool) = tool else {
            self.marks = None;
            return;
        };
        self.stop_picking();
        self.moving = false;
        self.cursors = None;
        match &mut self.marks {
            Some(m) => m.tool = tool,
            None => self.marks = Some(Marks::new(tool)),
        }
    }

    /// Markierte Werte je Kurve: Datei, Stand ihrer Daten, Spalte und Zeilen ab Datenbeginn
    pub fn marked(&self) -> Vec<(u64, u64, ColSrc, Arc<Vec<u32>>)> {
        let Some(m) = &self.marks else { return vec![] };
        self.series.iter().filter_map(|s| Some((s.doc, s.raw_rev, s.col, m.sets.get(&s.id)?.at.clone()))).filter(|s| !s.3.is_empty()).collect()
    }

    pub fn clear_marks(&mut self) {
        if let Some(m) = &mut self.marks {
            m.sets.clear();
        }
    }

    /// Kurven, auf die das Werkzeug wirkt
    /// Wie in der Dateiliste angehakt: nur die gemeinsamen Dateien. Zeigt die gewählte Datei keine Kurve, gelten alle.
    fn markable(&self) -> Vec<usize> {
        let only = self.marks.as_ref().and_then(|m| m.only);
        let shown = |i: &usize| self.visible(&self.series[*i]);
        let team = self.targets(self.current);
        let ours = (0..self.series.len()).filter(shown).any(|i| team.contains(&self.series[i].doc));
        let mine = |i: &usize| !ours || team.contains(&self.series[*i].doc);
        (0..self.series.len()).filter(shown).filter(mine).filter(|&i| only.is_none_or(|id| id == self.series[i].id)).collect()
    }

    /// Alle sichtbaren Kurven gehören zum Werkzeug.
    fn everything(&self) -> bool {
        let only = self.marks.as_ref().and_then(|m| m.only);
        let n = self.series.iter().filter(|s| self.visible(s)).count();
        only.is_none() && self.markable().len() == n
    }

    /// Dateien der Kurven, die gemessen werden
    #[cfg(test)]
    pub fn measured_docs(&mut self, current: u64) -> Vec<u64> {
        self.current = current;
        self.measured().into_iter().map(|i| self.series[i].doc).collect()
    }

    /// Gemessen wird die Auswahl, ohne Auswahl jede Kurve ganz.
    fn measured(&self) -> Vec<usize> {
        let mut v = self.markable();
        if let Some(m) = self.marks.as_ref().filter(|m| m.count() > 0) {
            v.retain(|&i| m.sets.contains_key(&self.series[i].id));
        }
        v
    }

    /// Vergisst Auswahlen, deren Daten sich geändert haben, und rechnet, was fehlt.
    pub(super) fn sync_marks(&mut self) {
        if !self.can_pick() {
            self.cursors = None;
        }
        if self.marks.is_some() && (!self.can_pick() || self.best.is_some()) {
            self.marks = None;
        }
        let shown: Vec<bool> = self.series.iter().map(|s| self.visible(s)).collect();
        let Some(m) = &mut self.marks else { return };
        if m.only.is_some_and(|id| !self.series.iter().zip(&shown).any(|(s, v)| s.id == id && *v)) {
            m.only = None;
        }
        // Ausgeblendetes soll niemand versehentlich löschen.
        m.sets.retain(|id, set| {
            let raw = self.series.iter().zip(&shown).find(|(s, v)| s.id == *id && **v).and_then(|(s, _)| s.raw.as_ref());
            !set.at.is_empty() && raw.is_some_and(|r| Arc::ptr_eq(&r.0, &set.raw.0) && Arc::ptr_eq(&r.1, &set.raw.1))
        });
        if m.tool != Tool::Measure {
            m.jobs.clear();
            return;
        }
        let list = self.measured();
        let models = self.measure.chosen();
        let Some(m) = &mut self.marks else { return };
        let ids: Vec<u64> = list.iter().map(|&i| self.series[i].id).collect();
        m.found.retain(|id, _| ids.contains(id));
        m.jobs.retain(|id, _| ids.contains(id));
        for &i in &list {
            let s = &self.series[i];
            if let Some((_, j)) = m.jobs.get(&s.id) {
                let r = match j.poll() {
                    Poll::Pending => continue,
                    Poll::Ready(r) => r.map(Arc::new),
                    Poll::Failed => None,
                };
                let (basis, _) = m.jobs.remove(&s.id).unwrap();
                m.found.insert(s.id, (basis, r));
            }
            let Some(curve) = s.curve.clone().filter(|_| !s.stale && s.job.is_none()) else { continue };
            let want = Basis { curve, at: m.sets.get(&s.id).map(|s| s.at.clone()), shift: [s.dx, s.dy], models: models.clone() };
            if m.found.get(&s.id).is_none_or(|f| f.0 != want) && m.jobs.len() < 8 {
                let work = want.clone();
                m.jobs.insert(s.id, (want, Job::spawn("Kennwerte", move |_| work.measure())));
            }
        }
    }

    pub fn measuring(&self) -> bool {
        self.marks.as_ref().is_some_and(|m| !m.jobs.is_empty())
    }

    // ---- Im Diagramm ------------------------------------------------------------------

    /// Maus im Diagramm: Rahmen ziehen, Punkte anklicken. Zeichnet Auswahl und Ergebnisse.
    pub(super) fn mark_ui(&mut self, ui: &Ui, group: &[usize], r: &egui::Response, t: &PlotTransform, dark: bool) {
        if r.hovered() || r.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let group: Vec<usize> = self.markable().into_iter().filter(|i| group.contains(i)).collect();
        let mouse = ui.input(|i| i.pointer.latest_pos());
        let value = |p: Pos2| {
            let v = t.value_from_position(p);
            [v.x, v.y]
        };
        let remove = ui.input(|i| i.modifiers.command);
        let mut hits: Option<Vec<(usize, Vec<u32>)>> = None;
        let mut toggle = false;
        if let Some(p) = r.interact_pointer_pos().filter(|_| r.clicked_by(egui::PointerButton::Primary)) {
            let near = group.iter().filter_map(|&i| self.series[i].closest(t, p).map(|(d, k)| (d, i, k)));
            hits = Some(near.min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, i, k)| (i, vec![k])).into_iter().collect());
            toggle = true;
        }
        let Some(m) = &mut self.marks else { return };
        if r.drag_started_by(egui::PointerButton::Primary) {
            m.from = ui.input(|i| i.pointer.press_origin()).map(value);
        }
        let mut frame = m.from.zip(mouse).filter(|_| r.dragged() || r.drag_stopped());
        if r.drag_stopped() {
            m.from = None;
            if let Some((a, p)) = frame.take() {
                let b = value(p);
                hits = Some(group.iter().map(|&i| (i, self.series[i].inside(a, b))).filter(|h| !h.1.is_empty()).collect());
            }
        }
        if let Some(hits) = hits {
            m.missed = hits.is_empty();
            for (i, new) in hits {
                let s = &self.series[i];
                let Some(raw) = s.raw.clone() else { continue };
                let old = m.sets.get(&s.id).map(|s| s.at.clone()).unwrap_or_default();
                let remove = remove || toggle && old.binary_search(&new[0]).is_ok();
                m.sets.insert(s.id, Set { raw, at: Arc::new(merge(&old, &new, remove)) });
            }
            m.sets.retain(|_, s| !s.at.is_empty());
        }

        let tool = m.tool;
        let c = if tool == Tool::Erase { ui.visuals().error_fg_color } else { kit::of(ui).accent };
        let paint = ui.painter().with_clip_rect(*t.frame());
        for &i in &group {
            self.dots(&paint, i, t, c);
        }
        if tool == Tool::Measure {
            let mut lines = vec![];
            for i in self.measured().into_iter().filter(|i| group.contains(i)) {
                let color = colors::series(self.slot(&self.series[i]), dark);
                self.draw_results(ui, &paint, i, t, color, &mut lines);
            }
            // Gleichungen stehen gesammelt unten rechts. An den Kurven verdeckten sie einander und die Legende.
            let back = ui.visuals().extreme_bg_color;
            let most = ((t.frame().height() * 0.5 / 18.0) as usize).max(1);
            let mut at = t.frame().max - vec2(8.0, 6.0);
            for (text, color) in lines.into_iter().take(most).rev() {
                let g = paint.layout_no_wrap(text, FontId::proportional(12.5), color);
                let rect = Align2::RIGHT_BOTTOM.anchor_size(at, g.size());
                paint.rect_filled(rect.expand2(vec2(4.0, 1.5)), 2.0, back.gamma_multiply(0.88));
                paint.galley(rect.min, g, color);
                at.y -= 18.0;
            }
        }
        if let Some((a, p)) = frame {
            let a = t.position_from_point(&PlotPoint::new(a[0], a[1]));
            paint.rect(Rect::from_two_pos(a, p), 0.0, c.gamma_multiply(0.15), Stroke::new(1.5, c), StrokeKind::Inside);
        }
        if tool == Tool::Erase && self.marked_count() > 0 {
            let free = ui.memory(|m| m.focused().is_none()) && !egui::Popup::is_any_open(ui.ctx());
            if free && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Delete)) {
                self.wish = Some(Erase::Values);
            }
        }
    }

    pub(super) fn marked_count(&self) -> usize {
        self.marks.as_ref().map_or(0, Marks::count)
    }

    /// Markierte Messwerte. Was auf denselben Fleck fällt, wird nur einmal gezeichnet.
    fn dots(&mut self, paint: &egui::Painter, i: usize, t: &PlotTransform, color: Color32) {
        let s = &self.series[i];
        let (Some(m), Some(c)) = (&mut self.marks, &s.curve) else { return };
        let Some(set) = m.sets.get(&s.id) else { return };
        let (b, f) = (t.bounds(), t.frame());
        let key: DotKey = (
            Arc::as_ptr(c) as usize,
            Arc::as_ptr(&set.at) as usize,
            [b.min()[0], b.max()[0], b.min()[1], b.max()[1]].map(f64::to_bits),
            [f.min.x, f.max.x, f.min.y, f.max.y].map(f32::to_bits),
            [s.map[0].k, s.map[0].b, s.map[1].k, s.map[1].b].map(f64::to_bits),
        );
        if m.dots.get(&s.id).is_none_or(|d| d.0 != key) {
            let mut seen = HashSet::new();
            let n = c.x.len().min(c.y.len());
            let at = set.at.iter().map(|i| *i as usize).filter(|i| *i < n && c.x[*i].is_finite() && c.y[*i].is_finite());
            let v: Vec<Pos2> = at
                .map(|i| t.position_from_point(&s.plot_at(c.x[i], c.y[i])))
                .filter(|p| f.expand(4.0).contains(*p) && seen.insert(((p.x / 2.0) as i32, (p.y / 2.0) as i32)))
                .collect();
            m.dots.insert(s.id, (key, Arc::new(v)));
        }
        let dots = &m.dots[&s.id].1;
        if dots.len() <= 500 {
            for p in dots.iter() {
                paint.circle(*p, 4.0, color, Stroke::new(1.0, Color32::WHITE));
            }
            return;
        }
        let mut mesh = Mesh::default();
        for p in dots.iter() {
            mesh.add_colored_rect(Rect::from_center_size(*p, vec2(3.0, 3.0)), color);
        }
        paint.add(Shape::mesh(mesh));
    }

    /// Mittelwert, Streuband, Höchst- und Tiefstwert und Ausgleichskurven einer Kurve
    fn draw_results(&self, ui: &Ui, paint: &egui::Painter, i: usize, t: &PlotTransform, color: Color32, lines: &mut Vec<(String, Color32)>) {
        let (s, o) = (&self.series[i], &self.measure);
        let Some(r) = self.marks.as_ref().and_then(|m| m.found.get(&s.id)?.1.clone()) else { return };
        let at = |x: f64, y: f64| t.position_from_point(&s.plot_at(x - s.dx, y - s.dy));
        let ink = ui.visuals().strong_text_color();
        let back = ui.visuals().extreme_bg_color;
        let room = t.frame().shrink(5.0);
        let m = &r.stats;
        let [x0, x1] = m.x;
        if o.std && m.std > 0.0 {
            let band = Rect::from_two_pos(at(x0, m.mean - m.std), at(x1, m.mean + m.std));
            paint.rect_filled(band, 0.0, color.gamma_multiply(0.16));
        }
        if o.mean {
            let line = [at(x0, m.mean), at(x1, m.mean)];
            paint.extend(Shape::dashed_line(&line, Stroke::new(2.0, color.lerp_to_gamma(ink, 0.4)), 8.0, 4.0));
        }
        for (_, fit) in &r.fits {
            let Ok(fit) = fit else { continue };
            let line: Vec<Pos2> = (0..=240).map(|k| x0 + (x1 - x0) * k as f64 / 240.0).map(|x| at(x, fit.at(x))).collect();
            let tint = color.lerp_to_gamma(ink, 0.55);
            paint.line(line, Stroke::new(2.0, tint));
            if o.text {
                let x0 = if fit.model.raw_x() { 0.0 } else { base(s, m.x) };
                lines.push((format!("{}   R² {}", fit.text(x0, fmt_num), percent(fit.r2)), tint));
            }
        }
        if o.extremes {
            for (p, up, name) in [(m.max, -1.0, "Max"), (m.min, 1.0, "Min")] {
                let q = at(p[0], p[1]);
                if !t.frame().contains(q) {
                    continue;
                }
                paint.circle(q, 5.0, back, Stroke::new(2.0, color));
                let align = if up < 0.0 { Align2::CENTER_BOTTOM } else { Align2::CENTER_TOP };
                let g = paint.layout_no_wrap(format!("{name} {}", fmt_num(p[1])), FontId::proportional(12.0), ink);
                let tag = align.anchor_size(q + vec2(0.0, up * 8.0), g.size());
                // Am Rand nach innen rücken, damit die Zahl lesbar bleibt
                let by = vec2(
                    (room.min.x - tag.min.x).max(0.0) - (tag.max.x - room.max.x).max(0.0),
                    (room.min.y - tag.min.y).max(0.0) - (tag.max.y - room.max.y).max(0.0),
                );
                paint.rect_filled(tag.translate(by).expand(2.0), 2.0, back.gamma_multiply(0.8));
                paint.galley(tag.min + by, g, ink);
            }
        }
    }

    // ---- Leisten ----------------------------------------------------------------------

    /// Werkzeugzeile über dem Diagramm
    pub(super) fn mark_strip(&mut self, ui: &mut Ui) {
        let Some(tool) = self.tool() else { return };
        let many = self.many_docs();
        let only = self.marks.as_ref().and_then(|m| m.only);
        let mut wish = None;
        let mut done = false;
        kit::row(ui, |ui| {
            let (title, hint) = match tool {
                Tool::Measure => ("Messen", "Ohne Auswahl wird jede Kurve ganz gemessen."),
                Tool::Erase => ("Punkte löschen", "Gelöscht wird erst mit einem der beiden Knöpfe."),
            };
            ui.label(RichText::new(title).font(kit::bold(13.0)));
            // Nur die Kurven der gemeinsamen Dateien stehen zur Wahl.
            let all = if only.is_none() && !self.everything() { "Gemeinsame Kurven" } else { "Alle Kurven" };
            let pool: Vec<usize> = {
                let keep = self.marks.as_mut().map(|m| m.only.take());
                let v = self.markable();
                if let (Some(m), Some(k)) = (self.marks.as_mut(), keep) {
                    m.only = k;
                }
                v
            };
            let names: Vec<(u64, String)> = pool.iter().map(|&i| (self.series[i].id, self.short(&self.series[i]))).collect();
            let now = only.and_then(|id| names.iter().find(|n| n.0 == id)).map_or(all, |n| &n.1);
            let b = ui.button(format!("{} ⏷", kit::clip(ui, now, 150.0, FontId::proportional(13.0), true)));
            let b = b.on_hover_text("Auf welche Kurven Rahmen und Klicks wirken. Zur Wahl stehen die Kurven der Dateien, die in der Dateiliste gemeinsam angehakt sind.");
            let pick = kit::menu(&b, |ui| {
                let mut pick = ui.selectable_label(only.is_none(), all).clicked().then_some(None);
                egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                    for (id, n) in &names {
                        if ui.selectable_label(only == Some(*id), n).clicked() {
                            pick = Some(Some(*id));
                        }
                    }
                });
                pick
            });
            if let (Some(Some(p)), Some(m)) = (pick, &mut self.marks) {
                m.only = p;
                // Was nicht mehr gemeint ist, soll auch nicht mehr markiert sein.
                m.sets.retain(|id, _| p.is_none_or(|p| p == *id));
                self.selected = p.or(self.selected);
            }
            let n = self.marked_count();
            if tool == Tool::Erase {
                for (text, hint, e) in [
                    ("Werte leeren", "Leert die markierten Zellen. Die Zeilen bleiben, die Kurve bekommt dort eine Lücke. Geht auch mit Entf.", Erase::Values),
                    ("Zeilen löschen", "Löscht die ganzen Zeilen mit allen Spalten aus der Tabelle", Erase::Rows),
                ] {
                    if ui.add_enabled(n > 0, egui::Button::new(text)).on_hover_text(hint).on_disabled_hover_text(hint).clicked() {
                        wish = Some(e);
                    }
                }
                let hint = "Nimmt das letzte Löschen in allen betroffenen Dateien zurück";
                if self.restorable && ui.button("Rückgängig").on_hover_text(hint).clicked() {
                    wish = Some(Erase::Undo);
                }
            }
            if n > 0 && ui.button("Aufheben").on_hover_text("Nichts mehr markieren").clicked() {
                self.clear_marks();
            }
            done = ui.button("Fertig").on_hover_text("Geht auch mit Esc").clicked();
            let Some(m) = &self.marks else { return };
            if m.missed && n == 0 {
                kit::warn(ui, "Dort liegt kein Messpunkt.");
            } else if n > 0 {
                let what = if n == 1 { "1 Punkt".into() } else { format!("{} Punkte", thousands(n as u64)) };
                let files: HashSet<u64> = self.series.iter().filter(|s| m.sets.contains_key(&s.id)).map(|s| s.doc).collect();
                let curves = if m.sets.len() == 1 { "1 Kurve".into() } else { format!("{} Kurven", m.sets.len()) };
                let files = if many && files.len() > 1 { format!(" aus {} Dateien", files.len()) } else { String::new() };
                let text = format!("{what} in {curves}{files}");
                ui.add(egui::Label::new(RichText::new(&text).weak()).truncate()).on_hover_text(text);
            } else {
                let how = "Rahmen ziehen oder Punkte anklicken";
                let more = format!("{how}. {hint} Mit Strg nimmt ein Rahmen Punkte wieder heraus, ebenso ein zweiter Klick auf einen Punkt.");
                ui.add(egui::Label::new(how).truncate()).on_hover_text(more);
            }
        });
        if wish.is_some() {
            self.wish = wish;
        }
        if done {
            self.marks = None;
        }
    }

    /// Name einer Kurve, bei mehreren Dateien so, dass sie sich unterscheidet
    fn short(&self, s: &Series) -> String {
        let file = self.files.get(&s.doc).map_or("", String::as_str);
        match (self.many_docs(), self.one_column()) {
            (true, true) => file.to_owned(),
            (true, false) => format!("{} · {file}", s.name),
            _ => s.name.clone(),
        }
    }

    /// Ergebnisse in der Seitenleiste
    pub(super) fn measure_ui(&mut self, ui: &mut Ui, dark: bool) {
        kit::section(ui, "messen", "Einzeichnen", true, |ui| {
            let o = &mut self.measure;
            kit::check_row(ui, &mut o.mean, "Mittelwert", "Zeichnet den Mittelwert jedes Bereichs als waagerechte Linie.");
            kit::check_row(ui, &mut o.std, "± Standardabweichung", "Zeichnet ein Band von einer Standardabweichung über und unter dem Mittelwert.");
            kit::check_row(ui, &mut o.extremes, "Minimum und Maximum", "Markiert den kleinsten und den größten Wert jedes Bereichs.");
            ui.label(RichText::new("Regression").font(kit::bold(12.5)));
            for (on, (_, name, hint)) in o.models.iter_mut().zip(&Model::ALL) {
                kit::check_row(ui, on, name, hint);
            }
            kit::row(ui, |ui| {
                let hint = "Polynom höheren Grades, etwa hoch 4 oder hoch 5. Hohe Grade schwingen zwischen den Punkten und taugen nicht zum Hochrechnen.";
                kit::check(ui, &mut o.poly, "Polynom vom Grad", hint);
                let most = crate::stats::MOST_DEGREE;
                ui.add_enabled(o.poly, egui::DragValue::new(&mut o.degree).range(2..=most).speed(0.05)).on_hover_text(format!("Höchste Potenz von x, 2 bis {most}"));
            });
            kit::check_row(ui, &mut o.power, "Potenz", "y = a·xᵇ, etwa für Federn, Strömung oder Kriechen. Alle X größer als null, alle Werte mit gleichem Vorzeichen.");
            kit::check_row(ui, &mut o.log, "Logarithmisch", "y = a + b·ln(x), für Verläufe, die immer langsamer steigen. Alle X größer als null.");
            if !o.chosen().is_empty() {
                kit::check_row(ui, &mut o.text, "Gleichung im Bild zeigen", "Schreibt Gleichung und Bestimmtheitsmaß R² neben die Ausgleichskurve im Diagramm.");
            }
        });
        let list = self.measured();
        let Some(m) = &self.marks else { return };
        let whole = m.count() == 0;
        let mut table: Vec<Vec<String>> = vec![];
        for &i in &list {
            let s = &self.series[i];
            let unit = if s.unit.is_empty() { String::new() } else { format!(" [{}]", s.unit) };
            let title = format!("{}{unit}", self.short(s));
            let time = s.x_kind.is_time();
            let at_x = |v: f64| if time { crate::ui::fmt_time(v, 0.001) } else { fmt_num(v) };
            let head = kit::clip(ui, &title, ui.available_width() - 40.0, kit::bold(13.0), true);
            kit::section(ui, &format!("messen{}", s.id), head, true, |ui| {
                kit::row(ui, |ui| {
                    kit::swatch(ui, colors::series(self.slot(s), dark));
                    ui.label(RichText::new(if whole { "Ganze Kurve" } else { "Nur die Auswahl" }).weak());
                    if m.jobs.contains_key(&s.id) {
                        ui.add(egui::Spinner::new().size(13.0));
                    }
                });
                let Some((_, Some(r))) = m.found.get(&s.id) else {
                    if m.found.contains_key(&s.id) {
                        kit::note(ui, "Hier gibt es keine gültigen Werte.");
                    }
                    return;
                };
                let (t, [a, z]) = (&r.stats, r.ends);
                let rows = [
                    ("Anzahl", t.n as f64, "Zahl der gültigen Messwerte"),
                    ("Minimum", t.min[1], ""),
                    ("Maximum", t.max[1], ""),
                    ("Spanne", t.max[1] - t.min[1], "Maximum minus Minimum"),
                    ("Mittelwert", t.mean, ""),
                    ("Median", t.median, "Die Hälfte der Werte liegt darunter, die andere darüber."),
                    ("Standardabweichung", t.std, "Streuung um den Mittelwert, als Stichprobe (n − 1)"),
                    ("Effektivwert (RMS)", t.rms, "Wurzel aus dem Mittel der Quadrate"),
                    ("Abstand in X", z[0] - a[0], "Vom ersten zum letzten Punkt"),
                    ("Abstand in Y", z[1] - a[1], "Vom ersten zum letzten Punkt"),
                ];
                let mut out = vec![title.clone()];
                for (k, (name, v, hint)) in rows.iter().enumerate() {
                    let text = match k {
                        0 => thousands(t.n as u64),
                        8 if time => format!("{} s", fmt_num(*v)),
                        _ => fmt_num(*v),
                    };
                    let hint = match k {
                        1 => format!("Bei X = {}", at_x(t.min[0])),
                        2 => format!("Bei X = {}", at_x(t.max[0])),
                        _ => hint.to_string(),
                    };
                    let r = ui.scope(|ui| kit::value(ui, name, &text)).response;
                    if !hint.is_empty() {
                        r.on_hover_text(hint);
                    }
                    out.push(format!("{v}").replace('.', ","));
                }
                for (name, fit) in &r.fits {
                    ui.add_space(4.0);
                    ui.label(RichText::new(name.as_str()).font(kit::bold(12.5)));
                    match fit {
                        Ok(f) => {
                            let x0 = if f.model.raw_x() { 0.0 } else { base(s, t.x) };
                            ui.add(egui::Label::new(f.text(x0, fmt_num)).wrap().selectable(true));
                            if x0 != 0.0 {
                                kit::note(ui, format!("x zählt ab {}{}", at_x(x0), if time { ", in Sekunden" } else { "" }));
                            }
                            let hint = "1 heißt, die Kurve trifft alle Punkte. 0 heißt, sie erklärt nicht mehr als der Mittelwert.";
                            ui.scope(|ui| kit::value(ui, "Bestimmtheitsmaß R²", &percent(f.r2))).response.on_hover_text(hint);
                            kit::value(ui, "Streuung um die Kurve", &fmt_num(f.rest));
                            out.extend([f.text(x0, fmt_num), format!("{}", f.r2).replace('.', ",")]);
                        }
                        Err(e) => {
                            kit::warn(ui, e);
                            out.extend([String::new(), String::new()]);
                        }
                    }
                }
                table.push(out);
            });
        }
        if !table.is_empty() && kit::buttons(ui, &[("Werte kopieren", "Alle Kennwerte als Tabelle, zum Einfügen in Excel", true)]).is_some() {
            let first = "\nAnzahl\nMinimum\nMaximum\nSpanne\nMittelwert\nMedian\nStandardabweichung\nEffektivwert\nAbstand in X\nAbstand in Y";
            let mut names: Vec<String> = first.split('\n').map(String::from).collect();
            for m in self.measure.chosen() {
                let name = m.name();
                names.extend([format!("{name} R²"), name].into_iter().rev());
            }
            let mut text = String::new();
            for (k, n) in names.iter().enumerate() {
                let cells: Vec<&str> = table.iter().map(|c| c.get(k).map_or("", String::as_str)).collect();
                text += &format!("{n}\t{}\n", cells.join("\t"));
            }
            ui.ctx().copy_text(text);
        }
    }

    /// Knöpfe im Menüband
    /// `true`, wenn das Fenster zum Auswerten der Kurven aufgehen soll
    pub(super) fn tools_ribbon(&mut self, ui: &mut Ui) -> bool {
        let can = self.can_pick() && !self.series.is_empty() && self.best.is_none();
        let some = !self.series.is_empty();
        let cursors = self.cursors_on();
        let mut flip = false;
        let study = kit::column(ui, |ui| {
            let mut tool = |ui: &mut Ui, tool: Tool, icon, name: &str, hint: &str| {
                let on = self.tool() == Some(tool);
                let b = ui.add_enabled_ui(can, |ui| kit::small(ui, icon, name, on)).inner;
                if b.on_hover_text(hint).on_disabled_hover_text("Geht mit Linien, Punkten und Balken.").clicked() {
                    self.set_tool((!on).then_some(tool));
                }
            };
            ui.horizontal(|ui| {
                tool(ui, Tool::Measure, icons::MEASURE, "Messen", "Kennwerte, Mittelwert und Regressionskurven für ganze Kurven oder markierte Bereiche");
                let hint = "Cursor A und B: Werte aller Kurven an zwei Stellen, ihr Abstand und bei Zeitachsen die Frequenz";
                let b = ui.add_enabled_ui(can, |ui| kit::icon(ui, icons::CURSOR, cursors)).inner;
                flip = b.on_hover_text(hint).on_disabled_hover_text("Geht mit Linien, Punkten und Balken.").clicked();
            });
            let hint = "Mittelkurve mit Streuband aus Wiederholungen, oder Empfindlichkeit, Linearität und Hysterese eines Sensors";
            let b = ui.add_enabled_ui(some, |ui| kit::small(ui, icons::MEAN, "Mittel, Kennlinie", false)).inner;
            let study = b.on_hover_text(hint).on_disabled_hover_text("Zeichne zuerst eine Kurve.").clicked();
            let hint = "Ausreißer von Hand markieren, auch in mehreren Kurven und Dateien zugleich, und in der Tabelle löschen";
            tool(ui, Tool::Erase, icons::ERASE, "Punkte löschen", hint);
            study
        });
        if flip {
            self.toggle_cursors();
        }
        study
    }

    /// Markiert dieselben Zeilen in allen Kurven, für Bildschirmfotos und Tests.
    pub fn mark_rows(&mut self, at: &[u32]) {
        let Some(m) = &mut self.marks else { return };
        for s in &self.series {
            if let Some(raw) = s.raw.clone() {
                m.sets.insert(s.id, Set { raw, at: Arc::new(at.to_vec()) });
            }
        }
    }

    /// Kennwerte der Kurve `i`, sobald sie gerechnet sind
    #[cfg(test)]
    pub fn measured_stats(&self, i: usize) -> Option<(Summary, Vec<Regression>)> {
        let r = self.marks.as_ref()?.found.get(&self.series[i].id)?.1.clone()?;
        Some((r.stats, r.fits.iter().filter_map(|f| f.1.clone().ok()).collect()))
    }
}

/// Ab wo `x` in den Gleichungen zählt: Bei Uhrzeiten und fernen Werten wären die Vorfaktoren sonst unlesbar.
fn base(s: &Series, x: [f64; 2]) -> f64 {
    let far = x[0].abs().max(x[1].abs()) > 100.0 * (x[1] - x[0]);
    if s.x_kind.is_time() || far { x[0] } else { 0.0 }
}

/// Bestimmtheitsmaß so genau, dass auch 0,99998 noch von 1 zu unterscheiden ist
fn percent(r2: f64) -> String {
    let d = if r2 < 1.0 { (2 - (1.0 - r2).log10().floor() as i32).clamp(3, 9) as usize } else { 3 };
    format!("{r2:.d$}").replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auswahl_vereinen_und_herausnehmen() {
        assert_eq!(merge(&[1, 5, 9], &[2, 5], false), [1, 2, 5, 9]);
        assert_eq!(merge(&[1, 5, 9], &[2, 5], true), [1, 9]);
        assert_eq!([percent(1.0), percent(0.5), percent(0.99998)], ["1,000", "0,500", "0,9999800"]);
    }
}
