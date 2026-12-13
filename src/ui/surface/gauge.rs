//! Messen in Heatmap und 3D-Ansicht: Kennwerte für Rahmen und einzelne Punkte.
//!
//! Gerechnet wird mit allen Werten aus der Datei, nicht mit dem verdichteten Bild, und zwar so,
//! wie sie gezeigt werden: ohne Ausreißer, abgeglichen und gefiltert.

use super::{AxisView, Surface, heavy, num};
use crate::core::clean::Smooth;
use crate::core::doc::Document;
use crate::core::grid::{Agg, Overview, Rect, Shot};
use crate::core::job::{Job, Poll, Progress};
use crate::core::view::View;
use crate::stats::{Sums, median};
use crate::ui::{app::thousands, icons, kit};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, RichText, Stroke, StrokeKind, Ui, vec2};
use egui_plot::{PlotPoint, PlotTransform};
use rayon::prelude::*;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

/// So viele Zellen auf einmal lesen
const BLOCK: f64 = 2e6;
/// Mehr Werte behält der Median nicht im Speicher.
const KEEP: f64 = 2e7;

/// Datenstand, Nullabgleich, Verfahren und Filter, für die ein Ergebnis gilt
type Key = (u64, [u64; 3], u8, Arc<Vec<Smooth>>);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Found {
    pub sums: Sums,
    pub median: f64,
    /// Der Median stammt aus einer Auswahl der Werte.
    sampled: bool,
    /// Wert und Lage in Rastereinheiten
    min: (f64, [f64; 2]),
    max: (f64, [f64; 2]),
}

struct Area {
    rect: Rect,
    /// Mit einem Klick gewählt
    point: bool,
    found: Option<(Key, Option<Found>)>,
}

#[derive(Default)]
pub(super) struct Gauge {
    areas: Vec<Area>,
    job: Option<(usize, Key, Job<Option<Found>>)>,
    /// Ecke, an der der Rahmen begonnen hat, in Werten der Achsen
    from: Option<[f64; 2]>,
}

/// Rechnet über alle Zellen in `r`.
fn measure(o: &Overview, v: &View, shot: &Shot, r: Rect, p: &Progress) -> Option<Found> {
    let along = if o.layout.flipped() { 0 } else { 1 };
    let (w, h) = (r.x1 - r.x0, r.y1 - r.y0);
    let (across, len) = if along == 0 { (h, w) } else { (w, h) };
    let step = (BLOCK / across).floor().max(1.0);
    let blocks = (len / step).ceil() as u64;
    p.total.store(blocks, Relaxed);
    let stride = (w * h / KEEP).ceil().max(1.0) as usize;
    let mut f = Found { sums: Sums::new([r.x0, r.x1], [r.y0, r.y1]), median: f64::NAN, sampled: stride > 1, min: (f64::INFINITY, [0.0; 2]), max: (f64::NEG_INFINITY, [0.0; 2]) };
    let mut kept: Vec<f64> = vec![];
    for k in 0..blocks {
        if p.cancelled() {
            return None;
        }
        let (a, b) = (k as f64 * step, ((k + 1) as f64 * step).min(len));
        let part = if along == 0 { Rect { x0: r.x0 + a, x1: r.x0 + b, ..r } } else { Rect { y0: r.y0 + a, y1: r.y0 + b, ..r } };
        let (nx, ny) = ((part.x1 - part.x0) as usize, (part.y1 - part.y0) as usize);
        let t = o.shot(&Shot { rect: part, w: nx, h: ny, ..shot.clone() }, Some(v), &Progress::default())?;
        let empty = Found { median: 0.0, ..f };
        let empty = Found { sums: empty.sums.empty(), min: (f64::INFINITY, [0.0; 2]), max: (f64::NEG_INFINITY, [0.0; 2]), ..empty };
        // Das Raster kann kleiner ausfallen als bestellt, wenn große Filter mitrechnen.
        let (dx, dy) = ((part.x1 - part.x0) / t.w as f64, (part.y1 - part.y0) / t.h as f64);
        let new = t.vals.par_chunks(t.w.max(1)).enumerate().fold(
            || empty,
            |mut f, (j, row)| {
                let y = part.y0 + (j as f64 + 0.5) * dy;
                for (i, z) in row.iter().enumerate().filter(|z| z.1.is_finite()) {
                    let (x, z) = (part.x0 + (i as f64 + 0.5) * dx, *z as f64);
                    f.sums.add(x, y, z);
                    if z < f.min.0 {
                        f.min = (z, [x, y]);
                    }
                    if z > f.max.0 {
                        f.max = (z, [x, y]);
                    }
                }
                f
            },
        );
        let new = new.reduce(|| empty, |mut a, b| {
            a.sums.merge(&b.sums);
            a.min = if b.min.0 < a.min.0 { b.min } else { a.min };
            a.max = if b.max.0 > a.max.0 { b.max } else { a.max };
            a
        });
        f.sums.merge(&new.sums);
        f.min = if new.min.0 < f.min.0 { new.min } else { f.min };
        f.max = if new.max.0 > f.max.0 { new.max } else { f.max };
        kept.extend(t.vals.iter().step_by(stride).filter(|v| v.is_finite()).map(|v| *v as f64));
        p.add(1);
    }
    if f.sums.n == 0.0 {
        return None;
    }
    f.median = if kept.is_empty() { f64::NAN } else { median(&mut kept) };
    Some(f)
}

impl Surface {
    pub fn measuring(&self) -> bool {
        self.gauge.is_some()
    }

    pub(super) fn gauge_button(&mut self, ui: &mut Ui) {
        kit::group(ui, "Auswerten", |ui| {
            let hint = "Kennwerte der Z-Werte für Rahmen und einzelne Punkte: Minimum, Maximum, Mittelwert, Streuung, Ebene und Wölbung";
            if kit::big(ui, icons::MEASURE, "Messen", self.measuring()).on_hover_text(hint).clicked() {
                self.gauge = if self.measuring() { None } else { Some(Gauge::default()) };
            }
        });
    }

    fn gauge_key(&self) -> Key {
        (self.generation, self.plane.map(f64::to_bits), self.agg as u8, self.steps.clone())
    }

    /// Nimmt fertige Ergebnisse entgegen und rechnet den nächsten Bereich.
    pub(super) fn update_gauge(&mut self, ctx: &egui::Context, doc: &Document, o: &Arc<Overview>) {
        if self.gauge.is_none() || self.plane_job.is_some() || self.build_job.is_some() {
            return;
        }
        let key = self.gauge_key();
        let (full, data) = (o.full(), self.data(doc));
        // Beim Messen zählen die Werte selbst. „Größte Abweichung“ wäre bei Einzelpunkten keine Mittelung.
        let agg = if self.agg == Agg::Peak { Agg::Mean } else { self.agg };
        let shot = Shot { agg, ..self.shot(full, 1, 1) };
        let Some(g) = &mut self.gauge else { return };
        // Eine andere Datei oder Einteilung macht alte Rahmen sinnlos.
        g.areas.retain(|a| a.rect.x1 <= full.x1 && a.rect.y1 <= full.y1);
        if let Some((i, k, j)) = &g.job {
            let r = match j.poll() {
                Poll::Pending => {
                    ctx.request_repaint_after(Duration::from_millis(30));
                    return;
                }
                Poll::Ready(r) => r,
                Poll::Failed => None,
            };
            if let Some(a) = g.areas.get_mut(*i) {
                a.found = Some((k.clone(), r));
            }
            g.job = None;
        }
        if let Some(i) = g.areas.iter().position(|a| a.found.as_ref().is_none_or(|f| f.0 != key)) {
            let (o, r) = (o.clone(), g.areas[i].rect);
            g.job = Some((i, key, Job::spawn("Messen", move |p| heavy(|| measure(&o, &data, &shot, r, p)))));
            ctx.request_repaint_after(Duration::from_millis(10));
        }
    }

    pub(super) fn gauge_job(&self) -> Option<kit::Busy> {
        Some(kit::Busy::of(&self.gauge.as_ref()?.job.as_ref()?.2, "Kennwerte werden gerechnet"))
    }

    /// Bricht erst die Rechnung ab, dann das Messen selbst.
    pub(super) fn cancel_gauge(&mut self) -> Option<&'static str> {
        let g = self.gauge.as_mut()?;
        if let Some((i, ..)) = g.job.take() {
            g.areas.remove(i);
            return Some("Messen dieses Bereichs abgebrochen.");
        }
        self.gauge = None;
        Some("Messen beendet.")
    }

    /// Nimmt einen Rahmen oder einen Punkt (in Rastereinheiten) auf, auf ganze Zellen gerundet.
    pub(super) fn add_area(&mut self, a: [f64; 2], b: [f64; 2], point: bool) {
        let (Some(o), Some(g)) = (&self.overview, &mut self.gauge) else { return };
        let full = o.full();
        let span = |p: f64, q: f64, top: f64| {
            let (p, q) = (p.min(q).floor().max(0.0), p.max(q));
            let q = if point { p + 1.0 } else { q.ceil() }.min(top.ceil());
            (p, q)
        };
        let ((x0, x1), (y0, y1)) = (span(a[0], b[0], full.x1), span(a[1], b[1], full.y1));
        if x1 > x0 && y1 > y0 {
            g.areas.push(Area { rect: Rect { x0, x1, y0, y1 }, point, found: None });
        }
    }

    /// Maus und Marken in der Heatmap
    pub(super) fn gauge_ui(&mut self, ui: &Ui, r: &egui::Response, t: &PlotTransform, [ax, ay]: [&AxisView; 2]) {
        if r.hovered() || r.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let units = |v: [f64; 2]| [ax.unit(v[0]), ay.unit(v[1])];
        let value = |p: Pos2| {
            let v = t.value_from_position(p);
            [v.x, v.y]
        };
        if let Some(p) = r.interact_pointer_pos().filter(|_| r.clicked_by(egui::PointerButton::Primary)) {
            let at = units(value(p));
            self.add_area(at, at, true);
        }
        let Some(g) = &mut self.gauge else { return };
        if r.drag_started_by(egui::PointerButton::Primary) {
            g.from = ui.input(|i| i.pointer.press_origin()).map(value);
        }
        let mouse = ui.input(|i| i.pointer.latest_pos());
        let mut frame = g.from.zip(mouse);
        if r.drag_stopped() {
            g.from = None;
            if let Some((a, b)) = frame.take() {
                self.add_area(units(a), units(value(b)), false);
            }
        }
        let paint = ui.painter().with_clip_rect(*t.frame());
        let screen = |x: f64, y: f64| t.position_from_point(&PlotPoint::new(ax.value(x), ay.value(y)));
        let g = self.gauge.as_ref().unwrap();
        for (k, a) in g.areas.iter().enumerate() {
            let c = a.rect;
            if a.point {
                tag(ui, &paint, screen((c.x0 + c.x1) / 2.0, (c.y0 + c.y1) / 2.0), k);
                continue;
            }
            let box_ = egui::Rect::from_two_pos(screen(c.x0, c.y0), screen(c.x1, c.y1));
            paint.rect(box_, 0.0, Color32::TRANSPARENT, Stroke::new(3.5, Color32::BLACK.gamma_multiply(0.6)), StrokeKind::Middle);
            paint.rect(box_, 0.0, Color32::TRANSPARENT, Stroke::new(1.5, Color32::WHITE), StrokeKind::Middle);
            tag(ui, &paint, box_.left_top(), k);
        }
        if let Some((a, b)) = frame {
            let a = t.position_from_point(&PlotPoint::new(a[0], a[1]));
            let c = kit::of(ui).accent;
            paint.rect(egui::Rect::from_two_pos(a, b), 0.0, c.gamma_multiply(0.2), Stroke::new(1.5, c), StrokeKind::Inside);
        }
    }

    /// Marken in der 3D-Ansicht; `at` liefert die Bildschirmlage zu Spalte, Zeile und Höhe.
    pub(super) fn gauge_marks(&self, ui: &Ui, paint: &egui::Painter, at: impl Fn(f64, f64, f64) -> Option<Pos2>) {
        for (k, a) in self.gauge.iter().flat_map(|g| g.areas.iter().enumerate()) {
            let Some((_, Some(f))) = &a.found else { continue };
            let (c, z) = (a.rect, f.sums.mean());
            if a.point {
                if let Some(p) = at((c.x0 + c.x1) / 2.0, (c.y0 + c.y1) / 2.0, z) {
                    tag(ui, paint, p, k);
                }
                continue;
            }
            let corners: Option<Vec<Pos2>> = [(c.x0, c.y0), (c.x1, c.y0), (c.x1, c.y1), (c.x0, c.y1)].into_iter().map(|(x, y)| at(x, y, z)).collect();
            if let Some(p) = corners {
                paint.add(egui::Shape::closed_line(p.clone(), Stroke::new(3.5, Color32::BLACK.gamma_multiply(0.6))));
                paint.add(egui::Shape::closed_line(p.clone(), Stroke::new(1.5, Color32::WHITE)));
                tag(ui, paint, p[0], k);
            }
        }
    }

    /// Werkzeugzeile über dem Bild
    pub(super) fn gauge_strip(&mut self, ui: &mut Ui, three_d: bool) {
        let (mut done, mut whole) = (false, false);
        kit::row(ui, |ui| {
            ui.label(RichText::new("Messen").font(kit::bold(13.0)));
            let hint = "Misst alle Werte der Datei. Bei sehr großen Dateien dauert das einen Moment.";
            whole = ui.button("Alles messen").on_hover_text(hint).clicked();
            let Some(g) = &mut self.gauge else { return };
            if !g.areas.is_empty() && ui.button("Auswahl löschen").clicked() {
                (g.areas, g.job) = (vec![], None);
            }
            done = ui.button("Fertig").on_hover_text("Geht auch mit Esc").clicked();
            let text = if three_d { "Punkte auf der Fläche anklicken. Rahmen ziehst du in der Heatmap." } else { "Rahmen ziehen oder Punkte anklicken" };
            ui.add(egui::Label::new(text).truncate());
        });
        if let (true, Some(o)) = (whole, &self.overview) {
            let r = o.full();
            self.add_area([r.x0, r.y0], [r.x1, r.y1], false);
        }
        if done {
            self.gauge = None;
        }
    }

    /// Ergebnisse in der Seitenleiste
    pub(super) fn gauge_panel(&mut self, ui: &mut Ui) {
        let Some(o) = self.overview.clone() else { return };
        let axes = self.axes(&o.layout);
        let unit = if self.z_unit.is_empty() { String::new() } else { format!(" {}", self.z_unit) };
        let z = |v: f64| format!("{}{unit}", num(v));
        let at = |k: usize, u: f64| axes[k].text(axes[k].value(u), axes[k].step.abs().min(1.0));
        let long = |k: usize, d: f64| format!("{}{}", num(d * axes[k].step), if axes[k].kind.is_time() { " s" } else { "" });
        let running = self.gauge.as_ref().and_then(|g| g.job.as_ref()).map(|j| j.0);
        let mut gone = None;
        let cloud = matches!(o.layout.form, crate::core::layout::Form::Cloud(_));
        let Some(g) = &self.gauge else { return };
        if g.areas.is_empty() {
            kit::section(ui, "messen_leer", "Messen", true, |ui| {
                kit::note(ui, "Zieh in der Heatmap einen Rahmen oder klicke Punkte an. Hier stehen dann die Kennwerte der Z-Werte.");
            });
        }
        let mut last: Option<[f64; 3]> = None;
        for (k, a) in g.areas.iter().enumerate() {
            let title = format!("{} · {}", k + 1, if a.point { "Punkt" } else { "Bereich" });
            kit::section(ui, &format!("messen{k}"), title, true, |ui| {
                let r = a.rect;
                kit::row(ui, |ui| {
                    let room = ui.available_width() - 30.0;
                    let text = format!("{} bis {}", at(0, r.x0), at(0, r.x1));
                    let text = if a.point { String::new() } else { text };
                    ui.add_sized([room, 20.0], egui::Label::new(RichText::new(text).weak()).truncate());
                    if kit::icon(ui, icons::CLOSE, false).on_hover_text("Nicht mehr messen").clicked() {
                        gone = Some(k);
                    }
                });
                let Some((_, found)) = &a.found else {
                    if running == Some(k) {
                        ui.add(egui::Spinner::new().size(14.0));
                    }
                    return;
                };
                let Some(f) = found else { return kit::note(ui, "Hier gibt es keine gültigen Werte.") };
                let mid = [(r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0];
                if a.point {
                    kit::value(ui, &axes[0].name, &at(0, mid[0]));
                    kit::value(ui, &axes[1].name, &at(1, mid[1]));
                    kit::value(ui, "Z", &z(f.sums.mean()));
                    if let Some(p) = last {
                        ui.label(RichText::new("Abstand zum vorigen Punkt").weak());
                        kit::value(ui, "in X", &long(0, mid[0] - p[0]));
                        kit::value(ui, "in Y", &long(1, mid[1] - p[1]));
                        kit::value(ui, "in Z", &z(f.sums.mean() - p[2]));
                    }
                    last = Some([mid[0], mid[1], f.sums.mean()]);
                    return;
                }
                kit::value(ui, if cloud { "Zellen mit Werten" } else { "Anzahl" }, &thousands(f.sums.n as u64));
                for (name, (v, p)) in [("Minimum", f.min), ("Maximum", f.max)] {
                    let hint = format!("Bei X = {}, Y = {}", at(0, p[0]), at(1, p[1]));
                    ui.scope(|ui| kit::value(ui, name, &z(v))).response.on_hover_text(hint);
                }
                kit::value(ui, "Spanne", &z(f.max.0 - f.min.0));
                kit::value(ui, "Mittelwert", &z(f.sums.mean()));
                kit::value(ui, if f.sampled { "Median (ungefähr)" } else { "Median" }, &z(f.median));
                kit::value(ui, "Standardabweichung", &z(f.sums.std()));
                kit::value(ui, "Effektivwert (RMS)", &z(f.sums.rms()));
                kit::value(ui, "Breite in X", &long(0, r.x1 - r.x0));
                kit::value(ui, "Höhe in Y", &long(1, r.y1 - r.y0));
                for (name, n) in [("Ausgleichsebene", 3), ("Quadratische Fläche", 6)] {
                    let Some(q) = f.sums.fit(n) else { continue };
                    ui.add_space(4.0);
                    ui.label(RichText::new(name).font(kit::bold(12.5)));
                    // Vorfaktoren gelten je Rastereinheit; gezeigt werden sie je Einheit der Achse.
                    let per = |v: f64, a: i32, b: i32| {
                        let v = v / axes[0].step.powi(a) / axes[1].step.powi(b);
                        if v.abs() < 1e-3 && v != 0.0 { format!("{v:.3e}").replace('.', ",") } else { num(v) }
                    };
                    kit::value(ui, if n == 3 { "Neigung in X" } else { "Neigung in X, Mitte" }, &per(q.c[1], 1, 0));
                    kit::value(ui, if n == 3 { "Neigung in Y" } else { "Neigung in Y, Mitte" }, &per(q.c[2], 0, 1));
                    if n == 6 {
                        kit::value(ui, "Wölbung x²", &per(q.c[3], 2, 0));
                        kit::value(ui, "Wölbung x·y", &per(q.c[4], 1, 1));
                        kit::value(ui, "Wölbung y²", &per(q.c[5], 0, 2));
                    }
                    let hint = "Standardabweichung der Werte um diese Fläche, also ohne Schieflage und bei der quadratischen auch ohne Wölbung";
                    ui.scope(|ui| kit::value(ui, "Streuung um die Fläche", &z(q.rest))).response.on_hover_text(hint);
                    kit::value(ui, "Bestimmtheitsmaß R²", &format!("{:.4}", q.r2).replace('.', ","));
                }
            });
        }
        if cloud && !g.areas.is_empty() {
            kit::note(ui, "Die Datei enthält Einzelpunkte. Fallen mehrere auf eine Zelle, zählt ihr Mittelwert.");
        }
        if let (Some(k), Some(g)) = (gone, &mut self.gauge) {
            g.areas.remove(k);
            // Die laufende Rechnung meint eine Nummer, die es so nicht mehr gibt.
            g.job = None;
        }
    }

    #[cfg(test)]
    pub fn gauge_found(&self, k: usize) -> Option<(Sums, f64, f64, f64)> {
        let f = self.gauge.as_ref()?.areas.get(k)?.found.as_ref()?.1?;
        Some((f.sums, f.median, f.min.0, f.max.0))
    }
}

/// Nummer einer Messung
fn tag(ui: &Ui, paint: &egui::Painter, at: Pos2, k: usize) {
    let c = kit::of(ui).accent;
    paint.circle(at, 9.0, c, Stroke::new(1.5, Color32::WHITE));
    paint.text(at + vec2(0.0, 0.5), Align2::CENTER_CENTER, (k + 1).to_string(), FontId::proportional(11.5), Color32::WHITE);
}

#[cfg(test)]
impl Surface {
    pub fn ready(&self) -> bool {
        self.overview.is_some() && self.build_job.is_none() && self.plane_job.is_none()
    }

    pub fn measure_for_test(&mut self, a: [f64; 2], b: [f64; 2], point: bool) {
        self.gauge.get_or_insert_default();
        self.add_area(a, b, point);
    }
}
