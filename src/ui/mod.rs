pub mod app;
mod chart;
mod colors;
mod complete;
mod gpu;
mod icons;
mod import;
mod kit;
mod link;
mod monitor;
mod report;
mod source;
mod study;
mod surface;
mod table;
#[cfg(test)]
mod tests;

use crate::core::detect::Kind;
use crate::core::parse::civil_from_days;
use crate::core::view::{Axis, View};
use eframe::egui::{self, DragValue, Ui, emath::Numeric};
use kit::section;
use surface::ticks;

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

/// Alle getippten Teile müssen vorkommen, in beliebiger Folge und ohne auf Groß und Klein zu achten.
fn matches(name: &str, query: &str) -> bool {
    let name = name.to_lowercase();
    query.to_lowercase().split_whitespace().all(|p| name.contains(p))
}

/// Spalten mit Suchfeld, in das sofort getippt werden kann. Pfeiltasten wählen, Enter übernimmt.
/// Liefert die gewählte Spalte; das Schließen ist Sache des Aufrufers.
fn column_list(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, v: &View, on: Option<usize>, show: &dyn Fn(usize) -> bool) -> Option<usize> {
    #[derive(Clone, Default)]
    struct State {
        text: String,
        mark: usize,
        pass: u64,
    }
    let id = egui::Id::unique(("spaltensuche", id));
    let mut st: State = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    let now = ui.ctx().cumulative_pass_nr();
    let fresh = st.pass + 2 < now || st.pass == 0;
    if fresh {
        st = State::default();
    }
    st.pass = now;
    ui.set_min_width(ui.available_width().clamp(300.0, 420.0));
    let key = |ui: &Ui, k| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
    let (up, down, enter) = (key(ui, egui::Key::ArrowUp), key(ui, egui::Key::ArrowDown), key(ui, egui::Key::Enter));
    let r = kit::wide(ui, egui::TextEdit::singleline(&mut st.text).hint_text("Tippen zum Suchen, z. B. Last"));
    if fresh {
        r.request_focus();
    }
    if r.changed() {
        st.mark = 0;
    }
    let name = |c: usize| {
        let u = v.col_unit(c);
        if u.is_empty() { v.col_name(c) } else { format!("{} [{u}]", v.col_name(c)) }
    };
    let hits: Vec<usize> = (0..v.n_cols()).filter(|&c| show(c) && (st.text.trim().is_empty() || matches(&name(c), &st.text))).collect();
    let searching = !st.text.trim().is_empty() || st.mark > 0 || down;
    st.mark = (st.mark + down as usize).saturating_sub(up as usize).min(hits.len().saturating_sub(1));
    let mut pick = if enter && searching { hits.get(st.mark).copied() } else { None };
    if hits.is_empty() {
        kit::note(ui, "Keine Spalte passt dazu.");
    }
    // Nur sichtbare Einträge aufbauen: Scannerdateien haben Tausende Spalten.
    let h = ui.spacing().interact_size.y;
    let mut area = egui::ScrollArea::vertical().id_salt(id).max_height(320.0).auto_shrink([false, true]);
    let line = h + ui.spacing().item_spacing.y;
    if fresh {
        let at = on.and_then(|c| hits.iter().position(|h| *h == c)).unwrap_or(0);
        area = area.vertical_scroll_offset((at as f32 - 4.0).max(0.0) * line);
    } else if up || down || r.changed() {
        area = area.vertical_scroll_offset((st.mark as f32 - 4.0).max(0.0) * line);
    }
    area.show_rows(ui, h, hits.len(), |ui, rows| {
        for k in rows {
            let chosen = if searching { k == st.mark } else { Some(hits[k]) == on };
            if ui.selectable_label(chosen, name(hits[k])).clicked() {
                pick = Some(hits[k]);
            }
        }
    });
    if searching && !hits.is_empty() {
        let n = app::thousands(hits.len() as u64);
        kit::note(ui, format!("{n} von {} Spalten, Enter nimmt die markierte", app::thousands(v.n_cols() as u64)));
    }
    ui.data_mut(|d| d.insert_temp(id, st));
    pick
}

/// Auswahl einer Achse: laufende Nummer, eine Spalte oder Datum + Uhrzeit aus zwei Spalten.
fn axis_picker(ui: &mut Ui, label: &str, v: &View, axis: &mut Axis, row: &str) -> bool {
    let before = *axis;
    let n = v.n_cols();
    let title = |a: Axis| match a {
        Axis::Row => row.to_owned(),
        Axis::Pair(..) => "Datum + Uhrzeit".to_owned(),
        a => v.axis_info(a).map_or("–".to_owned(), |i| i.0),
    };
    let at = |a: Axis| if let Axis::Col(c) = a { v.col_pos(c) } else { None };
    kit::prop(ui, label, "", |ui| {
        kit::combo_open(ui, (label, "achse"), title(*axis), |ui| {
            let mut done = ui.selectable_value(axis, Axis::Row, row).clicked();
            let pair = if let Axis::Pair(..) = *axis {
                *axis
            } else {
                v.date_clock().unwrap_or(Axis::Pair(v.col_src(0), v.col_src(1.min(n.max(1) - 1))))
            };
            if n > 1 {
                done |= ui.selectable_value(axis, pair, "Datum + Uhrzeit (zwei Spalten)").clicked();
            }
            ui.separator();
            if let Some(c) = column_list(ui, (label, "achse"), v, at(*axis), &|_| true) {
                *axis = Axis::Col(v.col_src(c));
                done = true;
            }
            if done {
                ui.close();
            }
        });
    });
    if let Axis::Pair(d, t) = axis {
        for (c, name) in [(d, "Datum"), (t, "Uhrzeit")] {
            kit::prop(ui, &format!("    {name}"), "", |ui| {
                kit::combo_open(ui, (label, name), title(Axis::Col(*c)), |ui| {
                    if let Some(k) = column_list(ui, (label, name), v, v.col_pos(*c), &|_| true) {
                        *c = v.col_src(k);
                        ui.close();
                    }
                });
            });
        }
    }
    *axis != before
}

/// Teilstrich einer Zeitachse: Das Datum steht nur am ersten und wenn der Tag wechselt.
fn fmt_mark(m: egui_plot::GridMark, range: &std::ops::RangeInclusive<f64>, kind: Kind, plain: fn(f64) -> String) -> String {
    if !kind.is_time() {
        return plain(m.value);
    }
    let day = |t: f64| (t / 86400.0).floor();
    let before = m.value - m.step_size;
    let dated = m.step_size >= 86400.0 || before < *range.start() || day(before) != day(m.value);
    let t = fmt_time(if dated { m.value } else { m.value - day(m.value) * 86400.0 }, m.step_size);
    // Ganze Minuten brauchen keine Sekunden.
    if (60.0..86400.0).contains(&m.step_size) { t.strip_suffix(":00").map(str::to_owned).unwrap_or(t) } else { t }
}

/// Beschriftung eines Achsenwerts.
fn fmt_axis(v: f64, step: f64, kind: Kind, plain: fn(f64) -> String) -> String {
    if kind.is_time() { fmt_time(v, step) } else { plain(v) }
}

/// Ziehen mit der mittleren Maustaste verschiebt die Ansicht, egal was die linke gerade tut.
fn middle_pan(p: &mut egui_plot::PlotUi<'_>) {
    if p.response().dragged_by(egui::PointerButton::Middle) {
        let (d, v, mut b) = (p.response().drag_delta(), p.transform().dvalue_dpos(), p.plot_bounds());
        b.translate((-d.x as f64 * v[0], -d.y as f64 * v[1]));
        p.set_plot_bounds(b);
        p.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
}

/// Eintrag der Dateiauswahl in Fenstern.
struct FileItem {
    id: u64,
    name: String,
    /// Gleicher Kopf wie die Ausgangsdatei
    same: bool,
}

/// Dateien ankreuzen, für die ein Vorgang gilt. Die Ausgangsdatei `own` gehört immer dazu.
fn pick_files(ui: &mut Ui, title: &str, files: &[FileItem], own: u64, on: &mut std::collections::HashSet<u64>) {
    on.insert(own);
    on.retain(|id| files.iter().any(|f| f.id == *id));
    if files.len() < 2 {
        return;
    }
    section(ui, title, format!("{title} {} von {} Dateien", on.len(), files.len()), true, |ui| {
        let same: Vec<u64> = files.iter().filter(|f| f.same).map(|f| f.id).collect();
        let all = format!("Alle mit gleichem Kopf ({})", same.len());
        match kit::buttons(ui, &[(&all, "", same.len() > 1), ("Nur diese", "", on.len() > 1)]) {
            Some(0) => on.extend(same),
            Some(_) => on.retain(|id| *id == own),
            None => {}
        }
        egui::ScrollArea::vertical().id_salt(title).max_height(190.0).show(ui, |ui| {
            for f in files {
                let mut v = on.contains(&f.id);
                let label = if f.same { f.name.clone() } else { format!("{}  (anderer Kopf)", f.name) };
                let hint = if f.id == own { "Die gewählte Datei gehört immer dazu." } else { "Angehakt: Gilt auch für diese Datei." };
                if ui.add_enabled_ui(f.id != own, |ui| kit::check_row(ui, &mut v, &label, hint)).inner.changed() {
                    if v { on.insert(f.id) } else { on.remove(&f.id) };
                }
            }
        });
    });
}
