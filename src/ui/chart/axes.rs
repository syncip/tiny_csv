//! Eigene Achsen für einzelne Kurven, Einheiten oder Dateien, und der Verlauf aller Verschiebungen.
//!
//! Eine eigene Achse bildet ihre Werte linear auf das Diagramm ab. Wer sie verschiebt oder streckt,
//! ändert nur diese Abbildung: An der Achse und am Zeiger stehen weiterhin die Messwerte.

use super::bestfit::{Fitted, NEUTRAL};
use super::{Chart, Form, Series, fmt_num};
use crate::core::detect::Kind;
use crate::core::doc::Document;
use crate::ui::{colors, kit, ticks};
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, Ui, pos2};
use egui_plot::{GridInput, GridMark, PlotTransform};
use std::collections::HashMap;

/// Platz je Y-Achse und je X-Achse
pub(super) const WIDTH: f32 = 66.0;
pub(super) const HEIGHT: f32 = 38.0;
/// So viele Schritte lassen sich zurücknehmen.
const STEPS: usize = 200;

/// Lage im Diagramm = `k` · Wert + `b`
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place {
    pub k: f64,
    pub b: f64,
}

impl Place {
    pub const ONE: Place = Place { k: 1.0, b: 0.0 };

    pub fn to(&self, v: f64) -> f64 {
        self.k * v + self.b
    }

    pub fn from(&self, p: f64) -> f64 {
        (p - self.b) / self.k
    }

    /// Bildet `from` auf `to` ab.
    fn fill(from: (f64, f64), to: (f64, f64)) -> Self {
        let k = (to.1 - to.0) / (from.1 - from.0);
        if k.is_finite() && k > 0.0 { Self { k, b: to.0 - k * from.0 } } else { Self { k: 1.0, b: (to.0 + to.1 - from.0 - from.1) / 2.0 } }
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(super) enum Key {
    Unit(String),
    Curve(u64),
    File(u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OwnY {
    Shared,
    Unit,
    Curve,
}

/// Lage aller Kurven und Achsen
#[derive(Clone, PartialEq)]
struct Layout {
    shifts: Vec<(u64, [f64; 4], Option<Fitted>)>,
    places: HashMap<Key, Place>,
    own: (OwnY, bool),
}

impl Layout {
    /// Hat sich etwas bewegt? Neue und entfernte Kurven zählen nicht.
    fn moved(&self, o: &Layout) -> bool {
        self.own != o.own
            || self.shifts.iter().any(|a| o.shifts.iter().any(|b| a.0 == b.0 && a != b))
            || self.places.iter().any(|(k, p)| o.places.get(k).is_some_and(|q| p != q))
    }
}

struct Step {
    layout: Layout,
    /// Bearbeitungsstand aller Dateien nach der Verschiebung
    revs: Vec<(u64, u64)>,
}

pub(super) struct Axes {
    pub own_y: OwnY,
    /// Jede Datei hat ihre eigene X-Achse.
    pub own_x: bool,
    pub(super) places: HashMap<Key, Place>,
    /// Wohin die Achsen ausgerichtet waren, bevor jemand sie verschoben hat
    pub(super) homes: HashMap<Key, Place>,
    last: Option<Layout>,
    undo: Vec<Step>,
    redo: Vec<Layout>,
}

impl Default for Axes {
    fn default() -> Self {
        Self { own_y: OwnY::Shared, own_x: false, places: HashMap::new(), homes: HashMap::new(), last: None, undo: vec![], redo: vec![] }
    }
}

/// Eine gezeichnete Achse
#[derive(Clone)]
pub(super) struct AxisLine {
    key: Key,
    pub place: Place,
    title: String,
    color: Option<Color32>,
    kind: Kind,
}

impl Axes {
    pub fn forget_file(&mut self, doc: u64) {
        self.places.remove(&Key::File(doc));
        self.homes.remove(&Key::File(doc));
    }

    /// Nach dem Speichern hat die Datei eine neue Nummer.
    pub fn rename_file(&mut self, old: u64, new: u64) {
        let swap = |m: &mut HashMap<Key, Place>| {
            if let Some(p) = m.remove(&Key::File(old)) {
                m.insert(Key::File(new), p);
            }
        };
        swap(&mut self.places);
        swap(&mut self.homes);
        self.last.iter_mut().chain(&mut self.redo).chain(self.undo.iter_mut().map(|s| &mut s.layout)).for_each(|l| swap(&mut l.places));
    }
}

impl Chart {
    /// Eigene Achsen gibt es nur, wo Messwerte über X liegen.
    pub(super) fn own_axes(&self) -> (OwnY, bool) {
        if matches!(self.form, Form::Line | Form::Scatter) { (self.axes.own_y, self.axes.own_x) } else { (OwnY::Shared, false) }
    }

    pub(super) fn y_key(&self, s: &Series) -> Option<Key> {
        match self.own_axes().0 {
            OwnY::Shared => None,
            OwnY::Unit => Some(Key::Unit(s.unit.clone())),
            OwnY::Curve => Some(Key::Curve(s.id)),
        }
    }

    pub(super) fn x_key(&self, s: &Series) -> Option<Key> {
        self.own_axes().1.then_some(Key::File(s.doc))
    }

    /// Wandern beide Kurven auf derselben eigenen Achse?
    pub(super) fn tied(&self, a: &Series, b: &Series) -> bool {
        let same = |f: &dyn Fn(&Series) -> Option<Key>| f(a).is_some_and(|k| Some(k) == f(b));
        same(&|s| self.x_key(s)) || same(&|s| self.y_key(s))
    }

    /// Wertebereich aller sichtbaren Kurven einer Achse, samt ihrer eigenen Verschiebung
    fn span(&self, key: &Key) -> Option<(f64, f64)> {
        let range = |s: &Series| {
            let b = s.curve.as_ref()?.bounds?;
            Some(if matches!(key, Key::File(_)) { (b[0] + s.dx, b[1] + s.dx) } else { (b[2] + s.dy, b[3] + s.dy) })
        };
        let on = |s: &&Series| self.visible(s) && (self.x_key(s).as_ref() == Some(key) || self.y_key(s).as_ref() == Some(key));
        self.series.iter().filter(on).filter_map(range).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
    }

    /// Anfängliche Lage: Y-Achsen füllen dieselbe Höhe, X-Achsen behalten ihre Teilung.
    fn default_place(&self, key: &Key) -> Option<Place> {
        let is_x = matches!(key, Key::File(_));
        let of = |s: &Series| if is_x { self.x_key(s) } else { self.y_key(s) };
        let first = self.series.iter().find(|s| self.visible(s))?;
        let reference = of(first)?;
        if reference == *key {
            return Some(Place::ONE);
        }
        let (a, b) = (self.span(&reference)?, self.span(key)?);
        if !is_x {
            return Some(Place::fill(b, a));
        }
        let mine = self.series.iter().find(|s| self.visible(s) && of(s).as_ref() == Some(key))?;
        if (&mine.x_name, mine.x_kind) != (&first.x_name, first.x_kind) {
            return Some(Place::fill(b, a));
        }
        let overlap = b.0 < a.1 && a.0 < b.1;
        Some(if overlap { Place::ONE } else { Place { k: 1.0, b: a.0 - b.0 } })
    }

    /// Gibt jeder Achse eine Lage und jeder Kurve ihre Abbildung ins Diagramm.
    pub(super) fn sync_axes(&mut self) {
        let keys: Vec<Key> = self.series.iter().filter(|s| self.visible(s)).flat_map(|s| [self.x_key(s), self.y_key(s)]).flatten().collect();
        for k in keys {
            if !self.axes.places.contains_key(&k) && !self.series.iter().any(|s| self.visible(s) && s.unsettled(self.form))
                && self.align(k)
            {
                (self.adapt, self.refit_y) = (true, true);
            }
        }
        self.sync_maps();
    }

    /// Richtet eine Achse neu aus.
    fn align(&mut self, k: Key) -> bool {
        let Some(p) = self.default_place(&k) else { return false };
        self.axes.homes.insert(k.clone(), p);
        self.axes.places.insert(k, p);
        true
    }

    fn sync_maps(&mut self) {
        let shifts = !matches!(self.form, Form::Histogram | Form::Spectrum);
        for i in 0..self.series.len() {
            let s = &self.series[i];
            let place = |k: Option<Key>| k.and_then(|k| self.axes.places.get(&k)).copied().unwrap_or(Place::ONE);
            let with = |p: Place, d: f64| Place { k: p.k, b: p.k * d + p.b };
            let m = [with(place(self.x_key(s)), s.dx), with(place(self.y_key(s)), s.dy)];
            self.series[i].map = if shifts { m } else { [Place::ONE; 2] };
        }
    }

    /// Lage, die beim Ziehen an Kurve `i` wandert: die eigene Achse, sonst die Kurve selbst.
    pub(super) fn position(&self, i: usize) -> [f64; 2] {
        let s = &self.series[i];
        let at = |k: Option<Key>, own: f64| k.map_or(own, |k| self.axes.places.get(&k).map_or(0.0, |p| p.b));
        [at(self.x_key(s), s.dx), at(self.y_key(s), s.dy)]
    }

    pub(super) fn set_position(&mut self, i: usize, to: [f64; 2]) {
        let keys = [self.x_key(&self.series[i]), self.y_key(&self.series[i])];
        for (a, (k, v)) in keys.into_iter().zip(to).enumerate() {
            match k {
                Some(k) => self.axes.places.entry(k).or_insert(Place::ONE).b = v,
                None if a == 0 => self.series[i].dx = v,
                None => self.series[i].dy = v,
            }
        }
        self.sync_maps();
    }

    pub fn set_axes(&mut self, y: OwnY, x: bool) {
        if (y, x) != (self.axes.own_y, self.axes.own_x) {
            (self.axes.own_y, self.axes.own_x) = (y, x);
            (self.adapt, self.refit_y) = (true, true);
        }
    }

    /// Achsen der Kurven in `group`, jede einmal
    pub(super) fn lines(&self, group: &[usize], x: bool, docs: &[&Document], dark: bool) -> Vec<AxisLine> {
        let mut out: Vec<AxisLine> = vec![];
        for s in group.iter().map(|&i| &self.series[i]) {
            let Some(key) = (if x { self.x_key(s) } else { self.y_key(s) }) else { continue };
            let color = Some(colors::series(self.slot(s), dark));
            if let Some(l) = out.iter_mut().find(|l| l.key == key) {
                // Mehrere Farben auf einer Achse: neutral beschriften
                if l.color != color {
                    l.color = None;
                }
                if matches!(key, Key::Unit(_)) && !l.title.split(", ").any(|n| n == s.name) {
                    l.title = format!("{}, {}", l.title, s.name);
                }
                continue;
            }
            let file = docs.iter().find(|d| d.id == s.doc).map_or("", |d| d.name.as_str());
            let title = match &key {
                Key::File(_) => format!("{} · {file}", s.x_name),
                Key::Curve(_) if self.by_doc() => file.to_owned(),
                _ => s.name.clone(),
            };
            let place = self.axes.places.get(&key).copied().unwrap_or(Place::ONE);
            out.push(AxisLine { key, place, title, color, kind: if x { s.x_kind } else { Kind::Number } });
        }
        if !x {
            for l in &mut out {
                let unit = group.iter().map(|&i| &self.series[i]).find(|s| self.y_key(s).as_ref() == Some(&l.key)).map_or("", |s| &s.unit);
                if !unit.is_empty() {
                    l.title = format!("{} [{unit}]", l.title);
                }
            }
        }
        out
    }

    /// Zeichnet eine Achse in `r` neben das Diagramm und nimmt Maus und Mausrad entgegen.
    pub(super) fn axis_ui(&mut self, ui: &mut Ui, l: &AxisLine, r: Rect, t: &PlotTransform) {
        let x = matches!(l.key, Key::File(_));
        let a = usize::from(!x);
        let frame = *t.frame();
        let (lo, hi) = (l.place.from(t.bounds().min()[a]), l.place.from(t.bounds().max()[a]));
        let ink = l.color.unwrap_or(ui.visuals().text_color());
        let font = FontId::proportional(12.0);
        // Die äußersten Beschriftungen ragen seitlich über die Achse hinaus.
        let paint = ui.painter().with_clip_rect(r.expand2(egui::vec2(if x { 70.0 } else { 1.0 }, 1.0)));
        let length = if x { frame.width() / 110.0 } else { frame.height() / 45.0 };
        let (marks, step) = ticks(lo, hi, f64::from(length.max(2.0)), l.kind);
        let range = lo..=hi;
        let place = |v: f64| {
            let p = t.position_from_point(&egui_plot::PlotPoint::new(l.place.to(v), l.place.to(v)));
            if x { p.x } else { p.y }
        };
        let text = |v: f64| crate::ui::fmt_mark(GridMark { value: v, step_size: step }, &range, l.kind, fmt_num);
        if x {
            paint.hline(frame.x_range(), r.min.y + 1.0, Stroke::new(1.5, ink));
            for v in marks {
                let p = place(v);
                paint.vline(p, r.min.y + 1.0..=r.min.y + 5.0, Stroke::new(1.0, ink));
                paint.text(pos2(p, r.min.y + 5.0), Align2::CENTER_TOP, text(v), font.clone(), ink);
            }
            let title = kit::clip(ui, &l.title, frame.width(), font.clone(), true);
            paint.text(pos2(frame.center().x, r.max.y), Align2::CENTER_BOTTOM, title, font, ink);
        } else {
            let right = r.max.x - 1.0;
            paint.vline(right, frame.y_range(), Stroke::new(1.5, ink));
            for v in marks {
                let p = place(v);
                paint.hline(right - 4.0..=right, p, Stroke::new(1.0, ink));
                paint.text(pos2(right - 6.0, p), Align2::RIGHT_CENTER, text(v), font.clone(), ink);
            }
            let title = kit::clip(ui, &l.title, frame.height(), font.clone(), false);
            let g = paint.layout_no_wrap(title, font, ink);
            let at = pos2(r.min.x, frame.center().y + g.size().x / 2.0);
            paint.add(egui::epaint::TextShape::new(at, g, ink).with_angle(-std::f32::consts::FRAC_PI_2));
        }

        let id = ui.scope_id().with(("achse", &l.key));
        let resp = ui.interact(r, id, Sense::click_and_drag());
        let hint = "Ziehen verschiebt nur diese Achse, das Mausrad streckt sie. Doppelklick richtet sie neu aus.";
        let resp = resp.on_hover_cursor(if x { egui::CursorIcon::ResizeHorizontal } else { egui::CursorIcon::ResizeVertical });
        let dragging = resp.dragged_by(egui::PointerButton::Primary);
        let resp = if dragging { resp } else { resp.on_hover_text(hint) };
        let mut p = l.place;
        if dragging {
            let d = resp.drag_delta();
            p.b += f64::from(if x { d.x } else { d.y }) * t.dvalue_dpos()[a];
        }
        if let Some(m) = resp.hover_pos() {
            let f = ui.input(|i| f64::from(((i.smooth_scroll_delta().x + i.smooth_scroll_delta().y) / 250.0).exp() * i.zoom_delta()));
            if f != 1.0 {
                let v = t.value_from_position(m);
                let at = if x { v.x } else { v.y };
                p = Place { k: p.k * f, b: at - (at - p.b) * f };
            }
        }
        if resp.double_clicked() {
            self.align(l.key.clone());
        } else if p != l.place && p.k.is_finite() && p.k > 0.0 && p.b.is_finite() {
            self.axes.places.insert(l.key.clone(), p);
            ui.ctx().request_repaint();
        }
    }

    /// Wahl der Achsen im Menüband
    pub(super) fn axes_menu(&mut self, ui: &mut Ui) {
        ui.set_width(330.0);
        let (mut y, mut x) = (self.axes.own_y, self.axes.own_x);
        let ys = [
            (OwnY::Shared, "Gemeinsam", "Alle Kurven teilen sich eine Y-Achse."),
            (OwnY::Unit, "Je Einheit", "Kurven mit gleicher Einheit teilen sich eine Y-Achse."),
            (OwnY::Curve, "Je Kurve", "Jede Kurve hat ihre eigene Y-Achse."),
        ];
        kit::prop(ui, "Y-Achse", "", |ui| kit::choice(ui, &mut y, &ys));
        let xs = [(false, "Gemeinsam", "Alle Dateien teilen sich eine X-Achse."), (true, "Je Datei", "Jede Datei hat ihre eigene X-Achse.")];
        kit::prop(ui, "X-Achse", "", |ui| kit::choice(ui, &mut x, &xs));
        self.set_axes(y, x);
        let own = y != OwnY::Shared || x;
        if kit::buttons(ui, &[("Achsen neu ausrichten", "Streckt alle eigenen Achsen wieder auf die volle Höhe", own)]).is_some() {
            let keys: Vec<Key> = self.axes.places.keys().cloned().collect();
            for k in keys {
            self.align(k);
        }
            self.fit = true;
        }
        let text = "Auf eigenen Achsen verschiebt „Verschieben“ nur die Achse, die Messwerte bleiben gleich. \
                    Du kannst auch direkt an einer Achse ziehen oder sie mit dem Mausrad strecken. Gilt für Linien und Punkte.";
        kit::note(ui, text);
    }

    // ---- Rückgängig ------------------------------------------------------------------

    fn layout(&self) -> Layout {
        Layout {
            shifts: self.series.iter().map(|s| (s.id, s.place(), s.fitted.clone())).collect(),
            places: self.axes.places.clone(),
            own: (self.axes.own_y, self.axes.own_x),
        }
    }

    /// Merkt sich jede abgeschlossene Änderung der Lage, egal wodurch sie entstand.
    pub(super) fn track(&mut self, ctx: &egui::Context, docs: &[&Document]) {
        let now = self.layout();
        let Some(last) = &self.axes.last else {
            self.axes.last = Some(now);
            return;
        };
        if *last == now {
            return;
        }
        // Ein Zug ist ein Schritt, ebenso eine Eingabe und ein bestätigter Best-Fit.
        let wheel = ctx.input(|i| i.pointer.any_down() || i.smooth_scroll_delta() != egui::Vec2::ZERO);
        if self.best.is_some() || wheel || ctx.text_edit_focused() {
            return;
        }
        if last.moved(&now) {
            let layout = self.axes.last.take().unwrap();
            self.axes.undo.push(Step { layout, revs: docs.iter().map(|d| (d.id, d.revision)).collect() });
            if self.axes.undo.len() > STEPS {
                self.axes.undo.remove(0);
            }
            self.axes.redo.clear();
        }
        self.axes.last = Some(now);
    }

    fn apply(&mut self, l: Layout) -> Layout {
        let old = self.layout();
        for s in &mut self.series {
            if let Some((_, p, f)) = l.shifts.iter().find(|l| l.0 == s.id) {
                s.set_place(*p);
                s.fitted = f.clone();
            }
        }
        self.axes.places.extend(l.places);
        self.refit_y |= l.own != (self.axes.own_y, self.axes.own_x);
        (self.axes.own_y, self.axes.own_x) = l.own;
        self.axes.last = Some(self.layout());
        self.sync_maps();
        self.adapt = true;
        old
    }

    /// Liegt eine Verschiebung zurück, die jünger ist als die letzte Bearbeitung der Datei?
    pub fn can_undo_move(&self, doc: &Document) -> bool {
        self.best.is_none()
            && self.axes.undo.last().is_some_and(|s| !doc.can_undo() || s.revs.iter().all(|r| r.0 != doc.id || r.1 == doc.revision))
    }

    /// Gibt es überhaupt eine Verschiebung zum Zurücknehmen, auch wenn danach die Datei bearbeitet wurde?
    pub fn can_take_back(&self) -> bool {
        self.best.is_none() && !self.axes.undo.is_empty()
    }

    pub fn can_redo_move(&self) -> bool {
        self.best.is_none() && !self.axes.redo.is_empty()
    }

    pub fn undo_move(&mut self) {
        if let Some(s) = self.axes.undo.pop() {
            let now = self.apply(s.layout);
            self.axes.redo.push(now);
        }
    }

    pub fn redo_move(&mut self, docs: &[&Document]) {
        if let Some(l) = self.axes.redo.pop() {
            let layout = self.apply(l);
            self.axes.undo.push(Step { layout, revs: docs.iter().map(|d| (d.id, d.revision)).collect() });
        }
    }

    /// Liegt irgendeine Kurve oder Achse nicht an ihrem Platz?
    pub fn displaced(&self) -> bool {
        let moved = |(k, p): (&Key, &Place)| self.axes.homes.get(k).is_some_and(|h| h != p);
        self.best.is_none() && (self.series.iter().any(|s| s.place() != NEUTRAL || s.fitted.is_some()) || self.axes.places.iter().any(moved))
    }

    /// Alle Kurven und Achsen wieder an ihren Platz
    pub(super) fn reset_moves(&mut self) {
        for s in &mut self.series {
            s.set_place(NEUTRAL);
            s.fitted = None;
        }
        let keys: Vec<Key> = self.axes.places.keys().cloned().collect();
        for k in keys {
            self.align(k);
        }
        self.adapt = true;
    }
}

/// Gitterlinien an den Teilstrichen einer eigenen Achse
pub(super) fn grid(l: &AxisLine, i: &GridInput) -> Vec<GridMark> {
    let (lo, hi) = (l.place.from(i.bounds.0), l.place.from(i.bounds.1));
    let n = ((i.bounds.1 - i.bounds.0) / i.base_step_size / 5.0).clamp(2.0, 20.0);
    let (marks, step) = ticks(lo, hi, n, l.kind);
    marks.into_iter().map(|v| GridMark { value: l.place.to(v), step_size: step * l.place.k }).collect()
}
