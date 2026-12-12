pub mod app;
mod chart;
mod colors;
mod gpu;
mod import;
mod surface;
mod table;
#[cfg(test)]
mod tests;

use crate::core::detect::Kind;
use crate::core::parse::civil_from_days;
use crate::core::view::{Axis, View};
use eframe::egui::{self, ComboBox, DragValue, Ui, emath::Numeric};

/// Zahlenfeld, das Komma und Punkt annimmt und mit Komma anzeigt.
fn num<N: Numeric>(v: &mut N) -> DragValue<'_> {
    DragValue::new(v)
        .custom_parser(parse_num)
        .custom_formatter(fmt_num)
}

fn parse_num(t: &str) -> Option<f64> {
    let mut t: String = t.chars().filter(|c| !c.is_whitespace()).map(|c| if c == '\u{2212}' { '-' } else { c }).collect();
    if t.contains(',') {
        t = t.replace('.', "").replace(',', ".");
    }
    t.parse().ok().filter(|v: &f64| v.is_finite())
}

fn fmt_num(v: f64, dec: std::ops::RangeInclusive<usize>) -> String {
    eframe::egui::emath::format_with_decimals_in_range(v, dec).replace('.', ",")
}

/// Zeitstempel passend zur Auflösung `step` (Sekunden).
fn fmt_time(t: f64, step: f64) -> String {
    let digits = if step < 1.0 { (-step.log10()).ceil().clamp(1.0, 6.0) as usize } else { 0 };
    let scale = 10f64.powi(digits as i32);
    let t = (t * scale).round() / scale;
    let day = (t / 86400.0).floor();
    let s = t - day * 86400.0;
    let (h, m, sec) = ((s / 3600.0) as u32, (s / 60.0) as u32 % 60, s % 60.0);
    let width = if digits > 0 { digits + 3 } else { 2 };
    let clock = format!("{h:02}:{m:02}:{sec:0width$.digits$}").replace('.', ",");
    if day == 0.0 {
        return clock; // reine Uhrzeit ohne Datum
    }
    let (_, mo, d) = civil_from_days(day as i64);
    if step >= 86400.0 { format!("{d:02}.{mo:02}.") } else { format!("{d:02}.{mo:02}. {clock}") }
}

/// Teilungen, die zu Sekunden, Minuten, Stunden und Tagen passen; jede ist Vielfaches der vorigen.
const TIME_STEPS: [f64; 14] =
    [1.0, 5.0, 10.0, 30.0, 60.0, 300.0, 600.0, 1800.0, 3600.0, 10800.0, 21600.0, 43200.0, 86400.0, 864000.0];

/// Kleinste runde Teilung in Sekunden, die mindestens `min` beträgt.
fn time_step(min: f64) -> f64 {
    let decade = |unit: f64| unit * 10f64.powf((min.max(1e-9) / unit).log10().ceil());
    if min <= 0.5 {
        return decade(1.0);
    } else if min > 864000.0 {
        return decade(86400.0);
    }
    TIME_STEPS.into_iter().find(|s| *s >= min).unwrap_or(864000.0)
}

/// Gitterlinien für Zeitachsen.
fn time_grid(i: egui_plot::GridInput) -> [f64; 3] {
    let a = time_step(i.base_step_size);
    let b = time_step(a * 4.0);
    [a, b, time_step(b * 4.0)]
}

/// Auswahl einer Achse: laufende Nummer, eine Spalte oder Datum + Uhrzeit aus zwei Spalten.
fn axis_picker(ui: &mut Ui, id: &str, v: &View, axis: &mut Axis, row: &str) -> bool {
    let before = *axis;
    let n = v.n_cols();
    let title = |a: Axis| match a {
        Axis::Row => row.to_owned(),
        Axis::Pair(..) => "Datum + Uhrzeit".to_owned(),
        a => v.axis_info(a).map_or("–".to_owned(), |i| i.0),
    };
    let list = |ui: &mut Ui, pick: &mut dyn FnMut(&mut Ui, usize)| {
        // Nur sichtbare Einträge aufbauen: Scannerdateien haben Tausende Spalten.
        let h = ui.text_style_height(&egui::TextStyle::Button) + 2.0 * ui.spacing().button_padding.y;
        egui::ScrollArea::vertical().max_height(320.0).show_rows(ui, h, n, |ui, rows| rows.for_each(|c| pick(ui, c)));
    };
    let w = (ui.available_width() - 8.0).clamp(90.0, 220.0);
    ComboBox::from_id_salt((id, "achse")).width(w).truncate().selected_text(title(*axis)).show_ui(ui, |ui| {
        ui.set_min_width(200.0);
        ui.selectable_value(axis, Axis::Row, row);
        let pair = if let Axis::Pair(..) = *axis { *axis } else { v.date_clock().unwrap_or(Axis::Pair(v.col_src(0), v.col_src(1.min(n.max(1) - 1)))) };
        if n > 1 {
            ui.selectable_value(axis, pair, "Datum + Uhrzeit (zwei Spalten)");
        }
        ui.separator();
        list(ui, &mut |ui, c| {
            ui.selectable_value(axis, Axis::Col(v.col_src(c)), v.col_name(c));
        });
    });
    if let Axis::Pair(d, t) = axis {
        for (c, name) in [(d, "Datum"), (t, "Uhrzeit")] {
            ui.horizontal(|ui| {
                ui.label(name);
                ComboBox::from_id_salt((id, name)).width((w - 56.0).max(70.0)).truncate().selected_text(title(Axis::Col(*c))).show_ui(ui, |ui| {
                    ui.set_min_width(180.0);
                    list(ui, &mut |ui, k| {
                        ui.selectable_value(c, v.col_src(k), v.col_name(k));
                    });
                });
            });
        }
    }
    *axis != before
}

/// Beschriftung eines Achsenwerts.
fn fmt_axis(v: f64, step: f64, kind: Kind, plain: fn(f64) -> String) -> String {
    if kind.is_time() { fmt_time(v, step) } else { plain(v) }
}
