//! Fenster „Best-Fit“: legt Kurven mit sofortiger Vorschau aufeinander.

use super::{Chart, Curve, Form, OwnY, Series, fmt_num};
use crate::core::detect::Kind;
use crate::core::doc::Document;
use crate::core::job::{Job, Poll};
use crate::fit::{self, Fit, Options};
use crate::ui::{icons, kit};
use eframe::egui::{self, RichText, Ui};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

/// Lage und Form einer Kurve vor dem Öffnen des Fensters
struct Base {
    id: u64,
    place: [f64; 4],
}

type Results = Vec<(u64, Result<Fit, String>)>;

pub(super) struct BestFit {
    /// Kurve, die liegen bleibt; `None`: alle rücken an ihren gemeinsamen Verlauf
    reference: Option<u64>,
    /// Kurven, die angepasst werden
    moving: HashSet<u64>,
    /// Achsen vor dem Öffnen. Aufeinanderlegen geht nur auf gemeinsamen.
    axes: (OwnY, bool),
    pub o: Options,
    /// Nur dieser X-Bereich zählt
    part: Option<(f64, f64)>,
    base: Vec<Base>,
    /// Wofür zuletzt gerechnet wurde
    key: String,
    job: Option<Job<Results>>,
    pub results: Results,
}

impl Series {
    pub(super) fn place(&self) -> [f64; 4] {
        [self.dx, self.dy, self.factor, self.tilt]
    }

    pub(super) fn set_place(&mut self, p: [f64; 4]) {
        self.bent |= (self.factor, self.tilt) != (p[2], p[3]);
        [self.dx, self.dy, self.factor, self.tilt] = p;
    }
}

impl Chart {
    /// Gibt es Kurven, die sich aufeinanderlegen lassen?
    pub fn fittable(&self) -> bool {
        !matches!(self.form, Form::Histogram | Form::Spectrum) && self.series.iter().filter(|s| self.visible(s)).count() > 1
    }

    /// Öffnet das Fenster. Die erste Kurve bleibt liegen, alle anderen wandern.
    pub fn open_fit(&mut self) {
        self.close_fit(false);
        let ids: Vec<u64> = self.series.iter().filter(|s| self.visible(s)).map(|s| s.id).collect();
        if ids.len() < 2 {
            return;
        }
        // Vorgeschlagen werden die Kurven mit der Einheit der gewählten; Kraft auf Weg legt kaum jemand.
        let unit = |id: &u64| self.series.iter().find(|s| s.id == *id).map(|s| s.unit.clone());
        let mine = self.selected.filter(|s| ids.contains(s)).and_then(|s| unit(&s)).or_else(|| unit(&ids[0]));
        let same: Vec<u64> = ids.iter().copied().filter(|i| unit(i) == mine).collect();
        let ids = if same.len() > 1 { same } else { ids };
        let axes = (self.axes.own_y, self.axes.own_x);
        self.set_axes(OwnY::Shared, false);
        self.best = Some(BestFit {
            reference: Some(ids[0]),
            moving: ids.into_iter().collect(),
            axes,
            o: self.fit_opts,
            part: None,
            base: self.series.iter().map(|s| Base { id: s.id, place: s.place() }).collect(),
            key: String::new(),
            job: None,
            results: vec![],
        });
    }

    /// Schließt das Fenster; ohne `keep` liegt danach alles wieder wie vorher.
    pub fn close_fit(&mut self, keep: bool) {
        let Some(b) = self.best.take() else { return };
        self.fit_opts = b.o;
        if !keep {
            self.restore(&b.base);
            self.set_axes(b.axes.0, b.axes.1);
            self.fit = true;
        }
    }

    fn restore(&mut self, base: &[Base]) {
        for s in &mut self.series {
            if let Some(b) = base.iter().find(|b| b.id == s.id) {
                s.set_place(b.place);
            }
        }
    }

    /// Rechnet nach jeder Änderung neu und zeigt das Ergebnis als Vorschau.
    fn refit(&mut self) {
        let Some(mut b) = self.best.take() else { return };
        let ready = |s: &&Series| self.visible(s) && s.plain.is_some() && !s.unsettled(self.form);
        let reference = self.series.iter().find(|s| Some(s.id) == b.reference);
        let wanted = |s: &&Series| Some(s.id) != b.reference && self.visible(s) && b.moving.contains(&s.id);
        let moving: Vec<&Series> = self.series.iter().filter(wanted).collect();
        if !moving.iter().all(ready) || reference.is_some_and(|r| !ready(&r)) {
            // Es fehlen noch Werte.
        } else if moving.len() < if reference.is_some() { 1 } else { 2 } {
            if !b.results.is_empty() || b.job.is_some() {
                self.restore(&b.base);
            }
            (b.job, b.results) = (None, vec![]);
            b.key.clear();
        } else {
            let ptr = |c: &Option<Arc<Curve>>| c.as_ref().map_or(0, |c| Arc::as_ptr(c) as usize);
            let list: Vec<(u64, usize)> = moving.iter().map(|s| (s.id, ptr(&s.plain))).collect();
            let lead = reference.map(|r| (r.id, ptr(&r.curve), [r.dx, r.dy]));
            let key = format!("{lead:?} {list:?} {:?} {:?}", b.o, b.part);
            if key != b.key {
                b.key = key;
                let (a, o, part) = (reference.map(|r| (r.curve.clone().unwrap(), [r.dx, r.dy])), b.o, b.part);
                let start = |s: &Series| b.base.iter().find(|x| x.id == s.id).map_or([s.dx, s.dy], |x| [x.place[0], x.place[1]]);
                let todo: Vec<_> = moving.iter().map(|s| (s.id, s.plain.clone().unwrap(), start(s))).collect();
                b.job = Some(Job::spawn("Best-Fit", move |p| {
                    let Some((a, off)) = a else {
                        let curves: Vec<(&[f64], &[f64])> = todo.iter().map(|t| (&t.1.x[..], &t.1.y[..])).collect();
                        let starts: Vec<[f64; 2]> = todo.iter().map(|t| t.2).collect();
                        return todo.iter().map(|t| t.0).zip(fit::together(&curves, &starts, part, &o, p)).collect();
                    };
                    let part = part.map(|p| (p.0 - off[0], p.1 - off[0]));
                    p.total.store(todo.len() as u64, Relaxed);
                    let mut out = vec![];
                    for (id, c, at) in todo {
                        if p.cancelled() {
                            break;
                        }
                        let f = fit::fit((&a.x, &a.y), (&c.x, &c.y), [at[0] - off[0], at[1] - off[1]], part, &o);
                        out.push((id, f.map(|f| Fit { dx: f.dx + off[0], dy: f.dy + off[1], ..f })));
                        p.add(1);
                    }
                    out
                }));
            }
        }
        match b.job.as_ref().map(Job::poll) {
            Some(Poll::Ready(r)) => {
                b.job = None;
                self.restore(&b.base);
                for (id, f) in &r {
                    if let (Some(s), Ok(f)) = (self.series.iter_mut().find(|s| s.id == *id), f) {
                        s.set_place([f.dx, f.dy, f.factor, f.tilt]);
                    }
                }
                b.results = r;
                // Beim Ausschnitt bleibt die Ansicht stehen, sonst änderte sie die Frage.
                self.fit |= b.part.is_none();
            }
            Some(Poll::Failed) => {
                b.job = None;
                b.results = vec![(0, Err("Best-Fit ist fehlgeschlagen.".into()))];
            }
            _ => {}
        }
        self.best = Some(b);
    }

    pub(super) fn fit_busy(&self) -> Option<kit::Busy> {
        Some(kit::Busy::of(self.best.as_ref()?.job.as_ref()?, "Best-Fit wird gerechnet"))
    }

    pub(super) fn cancel_fit(&mut self) -> bool {
        self.best.as_mut().is_some_and(|b| b.job.take().is_some())
    }

    /// Fenster über dem Diagramm
    pub fn windows(&mut self, ctx: &egui::Context, docs: &[&Document]) {
        let Some(b) = &self.best else { return };
        let here = |id: u64| self.series.iter().any(|s| s.id == id && self.visible(s));
        if b.reference.is_some_and(|r| !here(r)) || !self.fittable() || (self.axes.own_y, self.axes.own_x) != (OwnY::Shared, false) {
            self.close_fit(false);
            return;
        }
        let many = self.many_docs();
        let label = |s: &Series| match docs.iter().find(|d| d.id == s.doc) {
            Some(d) if many => format!("{} · {}", s.name, d.name),
            _ => s.name.clone(),
        };
        let names: Vec<(u64, String)> = self.series.iter().filter(|s| self.visible(s)).map(|s| (s.id, label(s))).collect();
        let view = self.last_bounds;
        let r = self.series.iter().find(|s| b.reference.is_none_or(|r| r == s.id));
        let x_unit = if r.is_some_and(|s| !matches!(s.x_kind, Kind::Number | Kind::Text)) { "s" } else { "" };
        let y_unit = r.map_or(String::new(), |s| s.unit.clone());
        let Some(b) = &mut self.best else { return };
        let mut done = None;
        let mut open = true;
        let right = ctx.content_rect().max.x - 520.0;
        kit::window("Best-Fit").default_pos(egui::pos2(right, 430.0)).open(&mut open).show(ctx, |ui| {
            ui.set_width(390.0);
            b.ui(ui, &names, view, x_unit, &y_unit);
            done = kit::footer(ui, "Anwenden", b.job.is_none() && b.results.iter().any(|r| r.1.is_ok()));
        });
        match done.or((!open).then_some(false)) {
            Some(keep) => self.close_fit(keep),
            None => self.refit(),
        }
    }
}

impl BestFit {
    fn ui(&mut self, ui: &mut Ui, names: &[(u64, String)], view: [f64; 4], x_unit: &str, y_unit: &str) {
        let name = |id: u64| names.iter().find(|n| n.0 == id).map_or("", |n| n.1.as_str());
        const MIDDLE: &str = "Gemeinsamer Verlauf aller Kurven";
        kit::prop(ui, "Bezug", "Worauf die angekreuzten Kurven gelegt werden", |ui| {
            kit::combo(ui, "fit_bezug", self.reference.map_or(MIDDLE, name), |ui| {
                let hint = "Keine Kurve bleibt liegen: Alle rücken aufeinander zu, bis sie sich im Mittel am besten decken.";
                ui.selectable_value(&mut self.reference, None, MIDDLE).on_hover_text(hint);
                ui.separator();
                for (id, n) in names {
                    ui.selectable_value(&mut self.reference, Some(*id), n);
                }
            });
        });
        let free: Vec<&(u64, String)> = names.iter().filter(|n| Some(n.0) != self.reference).collect();
        let on = free.iter().filter(|n| self.moving.contains(&n.0)).count();
        kit::row(ui, |ui| {
            ui.label(format!("Angepasst werden {on} von {} Kurven", free.len()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled(on > 0, egui::Button::new("Keine")).clicked() {
                    self.moving.clear();
                }
                if ui.add_enabled(on < free.len(), egui::Button::new("Alle")).clicked() {
                    self.moving.extend(names.iter().map(|n| n.0));
                }
            });
        });
        egui::ScrollArea::vertical().id_salt("fit_kurven").max_height(130.0).show(ui, |ui| {
            for (id, n) in free {
                let mut v = self.moving.contains(id);
                if kit::check_row(ui, &mut v, n).changed() {
                    if v { self.moving.insert(*id) } else { self.moving.remove(id) };
                }
            }
        });
        ui.separator();
        let o = &mut self.o;
        ui.columns(2, |c| {
            for (k, v, text, hint) in [
                (0, &mut o.x, "Verschieben in X", "Sucht die Lage, in der sich die Verläufe am besten decken."),
                (0, &mut o.y, "Verschieben in Y", "Gleicht einen festen Versatz der Werte aus."),
                (0, &mut o.scale, "Höhe skalieren", "Multipliziert die Werte mit einem Faktor, etwa bei verschiedener Empfindlichkeit."),
                (0, &mut o.tilt, "Neigung ausgleichen", "Gleicht eine gleichmäßige Drift über X aus."),
                (1, &mut o.robust, "Ausreißer ignorieren", "Einzelne stark abweichende Werte verlieren ihr Gewicht."),
            ] {
                kit::check_row(&mut c[k], v, text).on_hover_text(hint);
            }
            c[1].add_enabled_ui(o.x, |ui| {
                let hint = "Sucht über die ganze Länge. Ohne Haken nur rund um die jetzige Lage, etwa bei sich wiederholenden Verläufen.";
                kit::check_row(ui, &mut o.wide, "Überall suchen").on_hover_text(hint);
            });
            let mut part = self.part.is_some();
            let hint = "Nur der X-Bereich, der gerade zu sehen ist, entscheidet. Zoome auf die Stelle, die passen soll.";
            kit::check_row(&mut c[1], &mut part, "Nur Ausschnitt").on_hover_text(hint);
            self.part = part.then_some(match self.part {
                // Kleinste Änderungen der Ansicht rechnen nicht neu.
                Some(p) if (p.0 - view[0]).abs().max((p.1 - view[1]).abs()) < (view[1] - view[0]) * 1e-3 => p,
                _ => (view[0], view[1]),
            });
        });
        let o = self.o;
        ui.separator();
        if !(o.x || o.y || o.scale || o.tilt) {
            kit::note(ui, "Wähle aus, was angepasst werden darf.");
        }
        if on < if self.reference.is_some() { 1 } else { 2 } {
            let least = if self.reference.is_some() { "eine Kurve" } else { "zwei Kurven" };
            kit::note(ui, format!("Kreuze mindestens {least} an."));
        }
        let unit = |v: f64, u: &str| if u.is_empty() { fmt_num(v) } else { format!("{} {u}", fmt_num(v)) };
        ui.add_enabled_ui(self.job.is_none(), |ui| {
            if let [(_, Ok(f))] = &self.results[..] {
                kit::value(ui, "Verschiebung in X", &unit(f.dx, x_unit));
                kit::value(ui, "Verschiebung in Y", &unit(f.dy, y_unit));
                if o.scale {
                    kit::value(ui, "Faktor", &fmt_num(f.factor));
                }
                if o.tilt {
                    kit::value(ui, "Neigung je X-Einheit", &fmt_num(f.tilt));
                }
                let was = f.before.map_or("keine Überlappung".to_owned(), |v| unit(v, y_unit));
                kit::value(ui, "Mittlere Abweichung vorher", &was);
                kit::value(ui, "Mittlere Abweichung jetzt", &unit(f.after, y_unit));
                kit::value(ui, "Korrelation", &fmt_num((f.r * 1e4).round() / 1e4));
                kit::value(ui, "Verglichene Punkte", &crate::ui::app::thousands(f.n as u64));
            } else if self.results.len() > 1 {
                self.list(ui, &name);
            } else if let [(_, Err(e))] = &self.results[..] {
                kit::error(ui, e);
            }
            if self.results.iter().any(|r| r.1.as_ref().is_ok_and(|f| f.weak)) {
                kit::warn(ui, "Die Verläufe ähneln sich kaum. Der Faktor blieb deshalb bei 1.");
            }
        });
        if self.job.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("wird gerechnet …");
            });
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
        }
    }

    fn list<'a>(&self, ui: &mut Ui, name: &dyn Fn(u64) -> &'a str) {
        egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
            egui::Grid::new("fit_liste").num_columns(4).striped(true).spacing([14.0, 4.0]).show(ui, |ui| {
                for h in ["Kurve", "in X", "in Y", "Abweichung"] {
                    ui.label(RichText::new(h).weak());
                }
                ui.end_row();
                for (id, f) in &self.results {
                    let text = kit::clip(ui, name(*id), 130.0, egui::FontId::proportional(13.0), true);
                    ui.label(text).on_hover_text(name(*id));
                    match f {
                        Ok(f) => [f.dx, f.dy, f.after].into_iter().for_each(|v| _ = ui.label(fmt_num(v))),
                        Err(e) => _ = ui.label("passt nicht").on_hover_text(e),
                    }
                    ui.end_row();
                }
            });
        });
    }
}

/// Schaltfläche im Menüband
pub(super) fn button(ui: &mut Ui, on: bool, enabled: bool) -> bool {
    let hint = "Legt Kurven so aufeinander, dass sie sich am besten decken: verschieben, skalieren und Neigung ausgleichen, mit Vorschau.";
    let r = ui.add_enabled_ui(enabled, |ui| kit::small(ui, icons::BEST_FIT, "Best-Fit …", on)).inner;
    r.on_hover_text(hint).on_disabled_hover_text("Dafür müssen mindestens zwei Kurven zu sehen sein.").clicked()
}
