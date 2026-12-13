//! Fenster „Best-Fit“: legt Kurven mit sofortiger Vorschau aufeinander.

use super::{Chart, Curve, Form, OwnY, Series, fmt_num};
use crate::core::detect::Kind;
use crate::core::doc::Document;
use crate::core::job::{Job, Poll};
use crate::fit::{self, Fit, Options};
use crate::ui::{icons, kit};
use eframe::egui::{self, Ui};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

/// Lage und Form einer Kurve vor dem Öffnen des Fensters
struct Base {
    id: u64,
    place: [f64; 4],
}

/// Breite einer Ergebnisspalte
const COL: f32 = 92.0;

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
    /// Erste Breite des Fensters, passend zu den Namen
    width: f32,
    /// Unterer Rand der Kurvenliste
    below: f32,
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
        self.marks = None;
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
            width: 0.0,
            below: 0.0,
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
        let screen = ctx.content_rect();
        if b.width == 0.0 {
            let longest = names.iter().map(|n| kit::text_width(ctx, &n.1)).fold(0.0, f32::max);
            b.width = (longest + 3.0 * COL + 60.0).clamp(520.0, (screen.width() * 0.7).max(520.0));
        }
        let mid = egui::pos2(screen.max.x - b.width / 2.0 - 320.0, screen.center().y).max(egui::pos2(b.width / 2.0, 0.0));
        kit::window_at(ctx, "Best-Fit", b.width, mid).min_width(480.0).resizable(true).open(&mut open).show(ctx, |ui| {
            b.ui(ui, &names, view, x_unit, &y_unit);
            done = kit::footer(ui, "Anwenden", b.job.is_none() && b.results.iter().any(|r| r.1.is_ok()));
            kit::stretched(ui, "best_fit", b.below);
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
        let results = on > 1;
        if results {
            let (_, r) = ui.allocate_space(egui::vec2(ui.available_width(), kit::ROW - 6.0));
            for (k, h) in ["in X", "in Y", "Abweichung"].into_iter().enumerate() {
                let at = egui::pos2(r.max.x - (2 - k) as f32 * COL - 4.0, r.center().y);
                ui.painter().text(at, egui::Align2::RIGHT_CENTER, h, egui::FontId::proportional(12.0), ui.visuals().weak_text_color());
            }
        }
        let h = kit::stretch(ui, "best_fit", (free.len() as f32 * 26.0).min(182.0));
        let list = egui::ScrollArea::vertical().id_salt("fit_kurven").max_height(h).min_scrolled_height(h).auto_shrink(false);
        self.below = list.show(ui, |ui| self.list(ui, &free, results)).inner_rect.bottom();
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
        });
        let mut part = self.part.is_some();
        let hint = "Welcher Teil der Bezugskurve zählt. Für „Nur sichtbarer Teil“ zoome auf die Stelle, die passen soll.";
        kit::prop_w(ui, 130.0, "Was vergleichen", hint, |ui| {
            kit::choice(ui, &mut part, &[(false, "Ganze Kurven", hint), (true, "Nur sichtbarer Teil", hint)])
        });
        self.part = part.then_some(match self.part {
            // Kleinste Änderungen der Ansicht rechnen nicht neu.
            Some(p) if (p.0 - view[0]).abs().max((p.1 - view[1]).abs()) < (view[1] - view[0]) * 1e-3 => p,
            _ => (view[0], view[1]),
        });
        let hint = "Wie weit die Kurven in X wandern dürfen. Bei sich wiederholenden Verläufen trifft „Nur in der Nähe“ sicherer.";
        ui.add_enabled_ui(o.x, |ui| {
            kit::prop_w(ui, 130.0, "Wie weit schieben", hint, |ui| {
                kit::choice(ui, &mut o.wide, &[(true, "Beliebig weit", hint), (false, "Nur in der Nähe", hint)])
            })
        });
        if o.x {
            kit::note(ui, match (part, o.wide) {
                (false, true) => "Die ganzen Kurven werden verglichen und dürfen dafür beliebig weit wandern.",
                (false, false) => "Die ganzen Kurven werden verglichen und wandern höchstens um 5 % ihrer Länge.",
                (true, true) => "Der sichtbare Teil der Bezugskurve wird in den anderen Kurven über deren ganze Länge gesucht.",
                (true, false) => "Der sichtbare Teil zählt, und die Kurven wandern höchstens um 5 % ihrer Länge.",
            });
        }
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
            }
            self.remarks(ui);
        });
        if self.job.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("wird gerechnet …");
            });
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
        }
    }

    /// Kurven zum Ankreuzen, daneben ihr Ergebnis
    fn list(&mut self, ui: &mut Ui, free: &[&(u64, String)], results: bool) {
        let (ink, weak, bad) = (ui.visuals().text_color(), ui.visuals().weak_text_color(), ui.visuals().warn_fg_color);
        let font = egui::FontId::proportional(13.0);
        let put = |ui: &Ui, r: egui::Rect, k: usize, t: &str, c| {
            let x = r.max.x - (2 - k) as f32 * COL - 4.0;
            ui.painter().text(egui::pos2(x, r.center().y), egui::Align2::RIGHT_CENTER, t, font.clone(), c);
        };
        for (id, name) in free {
            let (_, r) = ui.allocate_space(egui::vec2(ui.available_width(), kit::ROW - 2.0));
            let mut left = r;
            if results {
                left.max.x -= 3.0 * COL;
            }
            let mut on = self.moving.contains(id);
            let mut c = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(left));
            if kit::check_row(&mut c, &mut on, name).changed() {
                if on { self.moving.insert(*id) } else { self.moving.remove(id) };
            }
            if !results {
                continue;
            }
            match self.results.iter().find(|f| f.0 == *id) {
                Some((_, Ok(f))) => [f.dx, f.dy, f.after].iter().enumerate().for_each(|(k, v)| put(ui, r, k, &fmt_num(*v), ink)),
                Some((_, Err(_))) => put(ui, r, 2, "passt nicht, Grund siehe unten", bad),
                None => (0..3).for_each(|k| put(ui, r, k, "–", weak)),
            }
        }
    }

    /// Warum etwas nicht ging und worauf sich das Ergebnis stützt
    fn remarks(&self, ui: &mut Ui) {
        let mut why: Vec<(&str, usize)> = vec![];
        for e in self.results.iter().filter_map(|r| r.1.as_ref().err()) {
            match why.iter_mut().find(|w| w.0 == e) {
                Some(w) => w.1 += 1,
                None => why.push((e, 1)),
            }
        }
        for (e, n) in why {
            let who = match n {
                1 if self.results.len() == 1 => String::new(),
                1 => "1 Kurve passt nicht: ".to_owned(),
                n => format!("{n} Kurven passen nicht: "),
            };
            kit::error(ui, who + e);
        }
        let any = |f: fn(&Fit) -> bool| self.results.iter().any(|r| r.1.as_ref().is_ok_and(f));
        if any(|f| f.cut) {
            kit::note(ui, "X steigt nicht durchgehend, etwa weil es am Ende zurückspringt oder vorn Nullen stehen. \
                Verglichen wird deshalb je Kurve nur das längste Stück mit steigendem X. Verschoben wird die ganze Kurve.");
        }
        if any(|f| f.weak) {
            kit::warn(ui, "Die Verläufe ähneln sich kaum. Der Faktor blieb deshalb bei 1.");
        }
    }
}

/// Schaltfläche im Menüband
pub(super) fn button(ui: &mut Ui, on: bool, enabled: bool) -> bool {
    let hint = "Legt Kurven so aufeinander, dass sie sich am besten decken: verschieben, skalieren und Neigung ausgleichen, mit Vorschau.";
    let r = ui.add_enabled_ui(enabled, |ui| kit::small(ui, icons::BEST_FIT, "Best-Fit …", on)).inner;
    r.on_hover_text(hint).on_disabled_hover_text("Dafür müssen mindestens zwei Kurven zu sehen sein.").clicked()
}
