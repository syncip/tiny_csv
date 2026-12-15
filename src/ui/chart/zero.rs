//! Nullabgleich: Messwerte im Diagramm mit Rahmen oder einzeln auswählen.
//!
//! Während der Auswahl erscheint die Kurve so, wie sie in den Nullabgleich hineingeht. Sonst
//! spränge sie nach jedem Rahmen, und die Rahmen passten nicht mehr zu ihr.

use super::{Chart, Curve, Form, Series};
use crate::dsp::{self, Area, Step, ZeroRef};
use crate::ui::{icons, kit};
use eframe::egui::{self, Color32, Pos2, Rect, RichText, Stroke, StrokeKind, Ui, pos2};
use egui_plot::{PlotPoint, PlotTransform};
use std::sync::Arc;

/// Größter Abstand eines Klicks vom Messpunkt in Bildpunkten
const REACH: f32 = 24.0;

pub(super) struct Picking {
    pub series: u64,
    /// Nummer des Schritts in der Vorverarbeitung
    pub step: usize,
    /// Ecke, an der der Rahmen begonnen hat
    from: Option<[f64; 2]>,
    /// Der letzte Rahmen oder Klick traf keinen Messpunkt.
    missed: bool,
    /// Zahl und Mittelwert der gewählten Werte, für diese Kurve und Auswahl
    found: Option<(Arc<Curve>, Vec<Area>, (usize, f64))>,
}

impl Picking {
    pub fn new(series: u64, step: usize) -> Self {
        Self { series, step, from: None, missed: false, found: None }
    }
}

/// Auswahl eines Nullabgleichs, falls der Schritt eine hat
fn areas(steps: &mut [Step], k: usize) -> Option<&mut Vec<Area>> {
    match steps.get_mut(k) {
        Some(Step::Zero(ZeroRef::Areas(a))) => Some(a),
        _ => None,
    }
}

/// Die Höhe eines Rahmens gilt nur für die Kurve, an der er gezogen ist: Andere liegen ja gerade auf anderer Höhe.
pub(super) fn for_others(steps: &[Step]) -> Vec<Step> {
    let mut steps = steps.to_vec();
    for s in &mut steps {
        if let Step::Zero(ZeroRef::Areas(a)) = s {
            a.iter_mut().for_each(|a| a.y = None);
        }
    }
    steps
}

impl Series {
    /// Auf welcher Höhe im Diagramm die Null des Nullabgleichs liegt
    pub(super) fn zero_height(&self) -> Option<f64> {
        let x = self.zero_x()?;
        Some(self.dy + if self.tilt == 0.0 { 0.0 } else { self.tilt * (x - crate::fit::origin(&self.plain.as_ref()?.x)) })
    }

    /// Wo in X die Null des Nullabgleichs liegt, falls die Kurve einen hat
    pub(super) fn zero_x(&self) -> Option<f64> {
        dsp::last_zero(&self.steps).and(self.zero_at)
    }
}

impl Chart {
    pub(super) fn can_pick(&self) -> bool {
        !matches!(self.form, Form::Histogram | Form::Spectrum)
    }

    pub fn picking(&self) -> bool {
        self.picking.is_some()
    }

    /// Beginnt die Auswahl für Kurve `i` und legt den Schritt an, wenn es ihn noch nicht gibt.
    pub fn pick_zero(&mut self, i: usize) {
        self.close_fit(false);
        let s = &mut self.series[i];
        let there = s.steps.iter().position(|s| matches!(s, Step::Zero(ZeroRef::Areas(_))));
        let k = there.unwrap_or_else(|| {
            s.steps.push(Step::Zero(ZeroRef::Areas(vec![])));
            s.steps.len() - 1
        });
        self.marks = None;
        self.picking = Some(Picking::new(s.id, k));
        self.selected = Some(s.id);
        self.propagate(i);
    }

    pub fn stop_picking(&mut self) {
        self.picking = None;
    }

    /// Beendet die Auswahl, wenn es ihren Schritt nicht mehr gibt, und hält die Kurve davor an.
    pub(super) fn sync_picking(&mut self) {
        let can = self.can_pick();
        if let Some(p) = &self.picking {
            let s = self.series.iter_mut().find(|s| s.id == p.series && Some(s.id) == self.selected);
            if !can || s.and_then(|s| areas(&mut s.steps, p.step)).is_none() {
                self.picking = None;
            }
        }
        for s in &mut self.series {
            let hold = self.picking.as_ref().filter(|p| p.series == s.id).map(|p| p.step);
            if s.hold != hold {
                s.hold = hold;
                s.stale = true;
            }
        }
    }

    /// Nach einem neuen Nullabgleich liegt die Null der Kurve auch im Diagramm bei 0. Ein Best-Fit
    /// oder eine Verschiebung davor hätte sie sonst auf anderer Höhe gelassen. Der Abgleich geht vor:
    /// Was von Hand verschoben war, auch in X, ist danach wieder an seinem Platz.
    pub(super) fn sync_zero(&mut self) {
        let mut done = vec![];
        // Im Best-Fit-Fenster gilt seine Vorschau; es rechnet ohnehin neu.
        let fitting = self.best.is_some();
        for s in self.series.iter_mut().filter(|s| s.hold.is_none() && !s.bent && !s.stale && s.job.is_none() && s.plain.is_some() && s.error.is_none()) {
            let z = dsp::last_zero(&s.steps);
            if z == s.zeroed.as_ref() {
                continue;
            }
            let fresh = z.is_some();
            s.zeroed = z.cloned();
            if fresh && !fitting {
                s.dx = s.computed_place()[0];
                s.dy = s.computed_place()[1];
            }
            if let (Some(x), Some(c)) = (s.zero_x(), &s.plain) {
                done.push((s.id, x - crate::fit::origin(&c.x)));
            }
            if let Some(h) = s.zero_height().filter(|h| *h != 0.0) {
                s.dy -= h;
                if let Some(f) = &mut s.fitted {
                    f.by[1] -= h;
                }
            }
        }
        done.into_iter().for_each(|(id, pivot)| self.zero_base(id, pivot));
    }

    /// Maus im Diagramm: Rahmen ziehen, Punkte anklicken. Zeichnet auch die bisherige Auswahl.
    pub(super) fn pick_ui(&mut self, ui: &Ui, i: usize, r: &egui::Response, t: &PlotTransform) {
        let [mx, my] = self.series[i].map;
        let at = |p: Pos2| {
            let v = t.value_from_position(p);
            [mx.from(v.x), my.from(v.y)]
        };
        let screen = |x: f64, y: f64| t.position_from_point(&PlotPoint::new(mx.to(x), my.to(y)));
        if r.hovered() || r.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let mouse = ui.input(|i| i.pointer.latest_pos());
        let mut add = None;
        let mut missed = None;
        if r.clicked_by(egui::PointerButton::Primary) {
            let hit = r.interact_pointer_pos().and_then(|p| {
                let (_, v) = self.nearest(&[i], t, p)?;
                ((screen(v[0], v[1]) - p).length() <= REACH).then_some(v)
            });
            add = hit.map(|v| Area::point(v[0], v[1]));
            missed = Some(add.is_none());
        }
        let Some(p) = &mut self.picking else { return };
        if r.drag_started_by(egui::PointerButton::Primary) {
            p.from = ui.input(|i| i.pointer.press_origin()).map(at);
        }
        let frame = p.from.zip(mouse).map(|(a, m)| (a, at(m)));
        if r.drag_stopped() && p.from.take().is_some() {
            if let (Some((a, b)), Some(c)) = (frame, &self.series[i].curve) {
                let new = Area::frame(a, b);
                let hit = dsp::picked(&c.x, &c.y, std::slice::from_ref(&new)).is_some();
                missed = Some(!hit);
                add = hit.then_some(new);
            }
        }
        if let Some(m) = missed {
            p.missed = m;
        }
        let dragging = p.from.is_some();
        let step = p.step;
        if let Some(new) = add {
            if let Some(list) = areas(&mut self.series[i].steps, step) {
                // Ein zweiter Klick auf denselben Punkt nimmt ihn wieder heraus.
                match list.iter().position(|a| *a == new) {
                    Some(k) => drop(list.remove(k)),
                    None => list.push(new),
                }
            }
            self.propagate(i);
        }

        let c = kit::of(ui).accent;
        let area = *t.frame();
        let paint = ui.painter().with_clip_rect(area);
        let boxed = |r: Rect| {
            paint.rect(r, 0.0, c.gamma_multiply(0.18), Stroke::new(1.5, c), StrokeKind::Inside);
        };
        for a in areas(&mut self.series[i].steps, step).into_iter().flatten() {
            let [x0, x1] = a.span();
            match a.y {
                Some([y0, y1]) if a.is_point() => {
                    paint.circle(screen(x0, (y0 + y1) / 2.0), 5.0, c, Stroke::new(1.5, Color32::WHITE));
                }
                Some([y0, y1]) => boxed(Rect::from_two_pos(screen(x0, y0), screen(x1, y1))),
                None => {
                    let (a, b) = (screen(x0, 0.0).x, screen(x1, 0.0).x);
                    boxed(Rect::from_min_max(pos2(a - 1.0, area.min.y), pos2(b + 1.0, area.max.y)));
                }
            }
        }
        if let (Some((a, b)), true) = (frame, dragging) {
            boxed(Rect::from_two_pos(screen(a[0], a[1]), screen(b[0], b[1])));
        }
    }

    /// Anleitung und Zwischenstand über dem Diagramm
    pub(super) fn pick_strip(&mut self, ui: &mut Ui) {
        let Some(p) = &mut self.picking else { return };
        let Some(s) = self.series.iter_mut().find(|s| s.id == p.series) else { return };
        let mut done = false;
        kit::row(ui, |ui| {
            ui.label(RichText::new("Nullabgleich:").font(kit::bold(13.0)));
            ui.label("Rahmen ziehen oder Punkte anklicken").on_hover_text(format!("Gilt für „{}“. Ein zweiter Klick nimmt einen Punkt zurück.", s.name));
            done = ui.button("Fertig").on_hover_text("Zeigt die abgeglichene Kurve. Geht auch mit Esc.").clicked();
            if p.missed {
                kit::warn(ui, "Dort liegt kein Messpunkt dieser Kurve.");
                return;
            }
            let settled = s.hold == Some(p.step) && !s.stale && s.job.is_none();
            let (Some(list), Some(c), true) = (areas(&mut s.steps, p.step), &s.curve, settled) else { return };
            if p.found.as_ref().is_none_or(|f| !Arc::ptr_eq(&f.0, c) || f.1 != *list) {
                let hit = dsp::picked(&c.x, &c.y, list).unwrap_or((0, f64::NAN));
                p.found = Some((c.clone(), list.clone(), hit));
            }
            if let Some((_, _, (n @ 1.., mean))) = &p.found {
                let what = if *n == 1 { "1 Messwert".into() } else { format!("{} Messwerte", crate::ui::app::thousands(*n as u64)) };
                ui.label(RichText::new(format!("{what}, Null liegt bei {}", super::fmt_num(*mean))).weak());
            }
        });
        if done {
            self.stop_picking();
        }
    }
}

/// Was die Liste der Schritte über das Diagramm wissen muss, um dort Bereiche wählen zu lassen
pub struct Picker {
    /// Schritt, für den gerade gewählt wird
    pub active: Option<usize>,
    /// X ist eine Zeitangabe.
    pub time: bool,
    /// In dieser Darstellung lässt sich auswählen.
    pub can: bool,
}

/// Liste der gewählten Bereiche und Punkte. Ohne Diagramm werden sie eingetippt.
pub(super) fn areas_ui(ui: &mut Ui, list: &mut Vec<Area>, step: usize, pick: Option<&mut Picker>) -> bool {
    let mut changed = false;
    let mut gone = None;
    let time = pick.as_ref().is_some_and(|p| p.time);
    if list.is_empty() {
        kit::warn(ui, "Noch nichts gewählt, die Kurve bleibt unverändert.");
    }
    egui::ScrollArea::vertical().id_salt(("bereiche", step)).max_height(170.0).show(ui, |ui| {
        for (k, a) in list.iter_mut().enumerate() {
            let hint = match a.y {
                Some([y0, y1]) if !a.is_point() => {
                    format!("In X und Y begrenzt, Y von {} bis {}. In anderen Dateien zählt nur X.", super::fmt_num(y0), super::fmt_num(y1))
                }
                _ => String::new(),
            };
            kit::row(ui, |ui| {
                let size = egui::vec2(ui.available_width() - 28.0, kit::ROW - 2.0);
                let r = ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_size(size);
                    let [x0, x1] = a.span();
                    let time_text = |v: f64| crate::ui::fmt_time(v, 0.001);
                    if a.is_point() {
                        let x = if time { time_text(x0) } else { super::fmt_num(x0) };
                        ui.add(egui::Label::new(format!("Punkt bei {x}")).truncate());
                    } else if time {
                        ui.add(egui::Label::new(format!("{} bis {}", time_text(x0), time_text(x1))).truncate());
                    } else {
                        let speed = ((x1 - x0).abs() / 200.0).max(1e-9);
                        changed |= kit::span(ui, |ui, k| {
                            ui.add(crate::ui::num(&mut a.x[k]).speed(speed).max_decimals(6).update_while_editing(false))
                        });
                    }
                });
                if !hint.is_empty() {
                    r.response.on_hover_text(hint);
                }
                if kit::icon(ui, icons::CLOSE, false).on_hover_text("Nicht mehr verwenden").clicked() {
                    gone = Some(k);
                }
            });
        }
    });
    if let Some(k) = gone {
        list.remove(k);
        changed = true;
    }
    let hit = match pick {
        Some(p) => {
            let on = p.active == Some(step);
            let text = if on { "Fertig" } else { "Im Diagramm …" };
            let items = [
                (text, "Rahmen um Messwerte ziehen oder einzelne Punkte anklicken", p.can),
                ("Eintippen", "Einen X-Bereich als Zahlen angeben", !time),
            ];
            let hit = kit::buttons(ui, &items);
            if hit == Some(0) {
                p.active = (!on).then_some(step);
            }
            hit == Some(1)
        }
        None => kit::buttons(ui, &[("Bereich hinzufügen", "Anfang und Ende in X angeben", true)]).is_some(),
    };
    if hit {
        let x = list.last().map_or([0.0, 1.0], |a| a.span());
        list.push(Area { x: if x[0] < x[1] { x } else { [x[0], x[0] + 1.0] }, y: None });
        changed = true;
    }
    changed
}
