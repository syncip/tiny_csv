//! Zwei senkrechte Cursor A und B: Werte aller Kurven an beiden Stellen und ihr Abstand, wie an einem Oszilloskop.

use super::{Chart, Curve, Series, fmt_num};
use crate::ui::{colors, kit};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Shape, Stroke, Ui, pos2, vec2};
use egui_plot::{PlotPoint, PlotTransform};

/// Lage der Cursor in X des Diagramms und welcher gerade gezogen wird
pub(super) struct Cursors {
    pub x: [f64; 2],
    drag: Option<usize>,
}

const NAMES: [&str; 2] = ["A", "B"];

/// Wert einer Kurve an der Stelle `x`, zwischen den Messpunkten linear
fn value_at(c: &Curve, x: f64) -> Option<f64> {
    let (xs, ys) = (&c.x[..], &c.y[..]);
    if xs.is_empty() {
        return None;
    }
    if !c.sorted {
        let i = (0..xs.len()).filter(|&i| xs[i].is_finite() && ys[i].is_finite()).min_by(|&a, &b| (xs[a] - x).abs().total_cmp(&(xs[b] - x).abs()))?;
        return Some(ys[i]);
    }
    let i = xs.partition_point(|&v| v < x);
    if i == 0 {
        return (xs[0] == x).then_some(ys[0]).filter(|v| v.is_finite());
    }
    if i >= xs.len() {
        return None;
    }
    let (x0, x1, y0, y1) = (xs[i - 1], xs[i], ys[i - 1], ys[i]);
    let f = if x1 > x0 { (x - x0) / (x1 - x0) } else { 0.0 };
    let y = y0 + (y1 - y0) * f;
    y.is_finite().then_some(y)
}

/// Werte einer Kurve an beiden Cursorn: X und Y so, wie die eigene Achse sie zeigt
pub(super) fn reading(s: &Series, at: [f64; 2]) -> Option<[(f64, Option<f64>); 2]> {
    let c = s.curve.as_ref()?;
    Some(at.map(|p| {
        let x = s.map[0].from(p);
        (x + s.dx, value_at(c, x).map(|y| y + s.dy))
    }))
}

impl Chart {
    pub fn cursors_on(&self) -> bool {
        self.cursors.is_some()
    }

    /// Schaltet die Cursor ein oder aus. Sie beginnen bei einem und zwei Dritteln des Ausschnitts.
    pub fn toggle_cursors(&mut self) {
        if self.cursors.take().is_some() {
            return;
        }
        self.set_tool(None);
        self.stop_picking();
        self.moving = false;
        let [a, b, ..] = self.last_bounds;
        let (a, b) = if b > a { (a, b) } else { (0.0, 1.0) };
        self.cursors = Some(Cursors { x: [a + (b - a) / 3.0, a + (b - a) * 2.0 / 3.0], drag: None });
    }

    /// Ziehen, Klicken und Zeichnen im Diagramm
    pub(super) fn cursor_ui(&mut self, ui: &Ui, group: &[usize], r: &egui::Response, t: &PlotTransform, dark: bool, input: bool) {
        let Some(c) = &mut self.cursors else { return };
        let screen = |x: f64| t.position_from_point(&PlotPoint::new(x, t.bounds().min()[1])).x;
        let value = |px: f32| t.value_from_position(pos2(px, t.frame().center().y)).x;
        let nearest = |c: &Cursors, px: f32| if (screen(c.x[0]) - px).abs() <= (screen(c.x[1]) - px).abs() { 0 } else { 1 };
        if r.hovered() && input {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if !input {
            c.drag = None;
        } else if r.drag_started_by(egui::PointerButton::Primary)
            && let Some(p) = ui.input(|i| i.pointer.press_origin())
        {
            c.drag = Some(nearest(c, p.x));
        }
        if let (Some(k), true, Some(p)) = (c.drag.filter(|_| input), r.dragged_by(egui::PointerButton::Primary), r.interact_pointer_pos()) {
            c.x[k] = value(p.x);
        }
        if r.drag_stopped() {
            c.drag = None;
        }
        if input
            && r.clicked_by(egui::PointerButton::Primary)
            && let Some(p) = r.interact_pointer_pos()
        {
            let k = nearest(c, p.x);
            c.x[k] = value(p.x);
        }
        let frame = *t.frame();
        let painter = ui.painter().with_clip_rect(frame);
        let ink = if dark { Color32::from_gray(225) } else { Color32::from_gray(40) };
        for (k, x) in c.x.iter().enumerate() {
            let px = screen(*x);
            let line = [pos2(px, frame.top()), pos2(px, frame.bottom())];
            painter.extend(Shape::dashed_line(&line, Stroke::new(1.5, ink), 6.0, 4.0));
            let tag = Rect::from_center_size(pos2(px, frame.top() + 10.0), vec2(18.0, 16.0));
            painter.rect_filled(tag, 3.0, ink);
            painter.text(tag.center(), Align2::CENTER_CENTER, NAMES[k], FontId::proportional(12.0), if dark { Color32::BLACK } else { Color32::WHITE });
        }
        // Wo die Cursor die Kurven schneiden
        let at = c.x;
        for &i in group {
            let s = &self.series[i];
            if !self.visible(s) {
                continue;
            }
            let Some(v) = reading(s, at) else { continue };
            let color = colors::series(self.slot(s), dark);
            for (k, (_, y)) in v.iter().enumerate() {
                let Some(y) = y else { continue };
                let p: Pos2 = t.position_from_point(&PlotPoint::new(at[k], s.map[1].to(y - s.dy)));
                painter.circle(p, 4.0, color, Stroke::new(1.5, ink));
            }
        }
    }

    /// Werte an den Cursorn, für die Seitenleiste
    pub(super) fn cursor_panel(&mut self, ui: &mut Ui, label: &dyn Fn(&Series) -> String, dark: bool) {
        let Some(c) = &self.cursors else { return };
        let at = c.x;
        kit::note(ui, "Linke Maustaste: den näheren Cursor ziehen oder hinsetzen. Die mittlere Maustaste verschiebt die Ansicht.");
        let mut copy = String::from("Kurve\tX A\tY A\tX B\tY B\tΔX\tΔY\n");
        let show = |v: f64, time: bool| if time { crate::ui::fmt_time(v, 0.001) } else { fmt_num(v) };
        let none = || "–".to_owned();
        for s in self.series.iter().filter(|s| self.visible(s)) {
            let Some([(xa, ya), (xb, yb)]) = reading(s, at) else { continue };
            let time = s.x_kind.is_time();
            // Sekunden je Einheit von X, wenn X eine Zeit ist
            let per = if time || s.x_name.ends_with("[s]") {
                Some(1.0)
            } else if s.x_name.ends_with("[ms]") {
                Some(1e-3)
            } else {
                None
            };
            let dx = xb - xa;
            let dy = ya.zip(yb).map(|(a, b)| b - a);
            let color = colors::series(self.slot(s), dark);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().rect_filled(r, 2.0, color);
                ui.add(egui::Label::new(RichText::new(label(s)).strong()).truncate());
            });
            egui::Grid::new(("cursor", s.id)).num_columns(3).spacing([12.0, 2.0]).show(ui, |ui| {
                ui.label("");
                ui.label(RichText::new("X").weak());
                ui.label(RichText::new(if s.unit.is_empty() { "Y".to_owned() } else { format!("Y [{}]", s.unit) }).weak());
                ui.end_row();
                for (k, (x, y)) in [(xa, ya), (xb, yb)].into_iter().enumerate() {
                    ui.label(NAMES[k]);
                    ui.label(show(x, time));
                    ui.label(y.map_or_else(none, fmt_num));
                    ui.end_row();
                }
                ui.label("Δ");
                ui.label(if time { format!("{} s", fmt_num(dx)) } else { fmt_num(dx) });
                ui.label(dy.map_or_else(none, fmt_num));
                ui.end_row();
                if let Some(per) = per.filter(|_| dx != 0.0) {
                    ui.label("1/Δ");
                    ui.label(format!("{} Hz", fmt_num(1.0 / (dx.abs() * per))));
                    ui.end_row();
                }
            });
            let y = |v: Option<f64>| v.map_or_else(String::new, fmt_num);
            copy += &format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\n", label(s), show(xa, time), y(ya), show(xb, time), y(yb), fmt_num(dx), y(dy));
        }
        ui.add_space(8.0);
        if kit::buttons(ui, &[("Werte kopieren", "Kopiert die Tabelle, zum Einfügen in Excel", true)]).is_some() {
            ui.ctx().copy_text(copy);
        }
    }

    /// Setzt die Cursor, für Bildschirmfotos und Tests.
    pub fn place_cursors(&mut self, a: f64, b: f64) {
        self.cursors = Some(Cursors { x: [a, b], drag: None });
    }

    /// Werte der Kurve `i` an beiden Cursorn
    #[cfg(test)]
    pub fn cursor_values(&self, i: usize) -> Option<[(f64, Option<f64>); 2]> {
        reading(&self.series[i], self.cursors.as_ref()?.x)
    }
}

#[cfg(test)]
mod tests {
    use super::{Curve, value_at};
    use std::sync::Arc;

    #[test]
    fn werte_zwischen_den_messpunkten() {
        let c = Curve::new(Arc::new(vec![0.0, 1.0, 2.0]), Arc::new(vec![0.0, 10.0, 30.0]));
        assert_eq!(value_at(&c, 0.5), Some(5.0));
        assert_eq!(value_at(&c, 1.5), Some(20.0));
        assert_eq!(value_at(&c, 0.0), Some(0.0));
        assert_eq!(value_at(&c, 3.0), None);
        let u = Curve::new(Arc::new(vec![2.0, 0.0, 1.0]), Arc::new(vec![1.0, 2.0, 3.0]));
        assert_eq!(value_at(&u, 0.9), Some(3.0));
    }
}
