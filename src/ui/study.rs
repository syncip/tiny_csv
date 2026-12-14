//! Fenster für Auswertungen über ganze Messreihen: Daten prüfen, Mittelkurve und Kennlinie.

use super::app::thousands;
use super::chart::{Chart, Sample, grid_color};
use super::link::thin;
use super::surface::num as short;
use super::{colors, fmt_mark, fmt_time, kit};
use crate::core::calc::Names;
use crate::core::detect::{Kind, split_unit};
use crate::core::doc::Document;
use crate::core::job::{Job, Poll};
use crate::core::view::Axis;
use crate::stats::Model;
use crate::study::{self, Characteristic, Check, Clock, Mean};
use eframe::egui::{self, Context, RichText, Sense, Ui, vec2};
use egui_plot::{FilledArea, HLine, Line, Plot, PlotPoints};

/// Was ein Fenster von der Anwendung verlangt
pub enum Act {
    Close,
    /// Ergebnis als neue Tabelle öffnen: Name und Inhalt als CSV
    Open(String, String),
    /// Spalte einer Datei in der Tabelle zeigen
    Column(u64, u64, usize),
    /// Formelspalte anlegen: Datei, Name, Einheit, Formel
    Formula(u64, String, String, String),
}

/// Zahl für eine Tabelle, mit Komma und allen Stellen
fn full(v: f64) -> String {
    if v.is_finite() { format!("{v}").replace('.', ",") } else { String::new() }
}

/// Text für ein CSV-Feld
fn field(s: &str) -> String {
    if s.contains([';', '"', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_owned() }
}

// ---- Daten prüfen ------------------------------------------------------------------------

/// So viele Spalten werden höchstens geprüft. Scannerdateien haben Tausende gleichartige.
const MOST: usize = 300;

struct Found {
    clock: Option<Clock>,
    rows: Vec<(usize, String, Check)>,
    /// Leere Zeilen am Ende; sie zählen bei keiner Spalte als fehlend.
    tail: usize,
}

/// Fenster „Daten prüfen“
pub struct Inspect {
    doc: u64,
    stamp: u64,
    job: Option<Job<Option<Found>>>,
    found: Option<Found>,
    only_odd: bool,
}

impl Inspect {
    pub fn new(doc: u64) -> Self {
        Self { doc, stamp: 0, job: None, found: None, only_odd: false }
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Zahl der geprüften und der auffälligen Spalten
    #[cfg(test)]
    pub fn result(&self) -> Option<(usize, usize, usize)> {
        let f = self.found.as_ref()?;
        Some((f.rows.len(), f.rows.iter().filter(|r| !r.2.notes().is_empty()).count(), f.clock.as_ref().map_or(0, |c| c.gaps.len())))
    }

    pub fn show(&mut self, ctx: &Context, docs: &[&Document]) -> Option<Act> {
        let Some(d) = docs.iter().find(|d| d.id == self.doc) else { return Some(Act::Close) };
        if !d.ready() {
            return None;
        }
        let x = Chart::guess_x(d);
        if self.stamp != d.stamp {
            (self.stamp, self.found) = (d.stamp, None);
            let v = d.view.clone();
            self.job = Some(Job::spawn("Daten prüfen", move |p| {
                let cols: Vec<usize> = (0..v.n_cols()).filter(|&c| v.kind(c) == Kind::Number).take(MOST).collect();
                let clock = if x == Axis::Row { None } else { study::clock(&v.axis_values(&[x], p)?.pop()?) };
                let mut rows = vec![];
                // In Gruppen, damit auch große Dateien in den Speicher passen
                for part in cols.chunks(8) {
                    let vals = v.extract(part, p)?;
                    let names = part.iter().map(|&c| (c, v.axis_info(Axis::Col(v.col_src(c))).map_or(String::new(), |i| i.0)));
                    rows.extend(names.zip(&vals).map(|((c, n), y)| (c, n, study::check(y))));
                }
                let tail = rows.iter().map(|r| r.2.tail).min().unwrap_or(0);
                rows.iter_mut().for_each(|r| (r.2.n, r.2.missing) = (r.2.n - tail, r.2.missing - tail));
                Some(Found { clock, rows, tail })
            }));
        }
        match self.job.as_ref().map(Job::poll) {
            Some(Poll::Ready(f)) => (self.job, self.found) = (None, f),
            Some(Poll::Failed) => self.job = None,
            Some(_) => ctx.request_repaint_after(std::time::Duration::from_millis(50)),
            None => {}
        }
        let (mut keep, mut act) = (true, None);
        kit::window(ctx, "Daten prüfen", 860.0).resizable(true).open(&mut keep).show(ctx, |ui| act = self.ui(ui, d, x));
        if keep { act } else { Some(Act::Close) }
    }

    fn ui(&mut self, ui: &mut Ui, d: &Document, x: Axis) -> Option<Act> {
        ui.add(egui::Label::new(RichText::new(&d.name).font(kit::bold(13.0))).truncate());
        let Some(f) = &self.found else {
            // Gleich so hoch wie später, sonst wüchse das Fenster nach unten aus dem Bild.
            ui.set_min_height(420.0);
            kit::row(ui, |ui| {
                if self.job.is_some() {
                    ui.spinner();
                    ui.label("Die Werte werden durchgesehen …");
                } else {
                    ui.label("Die Werte ließen sich nicht lesen.");
                }
            });
            return None;
        };
        let odd = f.rows.iter().filter(|r| !r.2.notes().is_empty()).count();
        ui.label(format!(
            "{} Zeilen, {} Zahlenspalten geprüft, {}",
            thousands(d.view.n_data_rows()),
            f.rows.len(),
            match odd {
                0 => "keine ist auffällig".to_owned(),
                1 => "eine ist auffällig".to_owned(),
                n => format!("{n} sind auffällig"),
            }
        ));
        if f.rows.len() == MOST {
            kit::note(ui, format!("Geprüft werden die ersten {MOST} Zahlenspalten."));
        }
        if f.tail > 0 {
            let t = if f.tail == 1 { "Die letzte Zeile ist leer und zählt nicht mit.".into() } else { format!("Die letzten {} Zeilen sind leer und zählen nicht mit.", thousands(f.tail as u64)) };
            kit::note(ui, t);
        }
        let mut act = None;
        ui.label(RichText::new("X-Achse").font(kit::bold(12.5)));
        match &f.clock {
            None => kit::note(ui, "Die Datei hat keine Spalte, die sich als X-Achse eignet."),
            Some(c) => {
                let (name, kind) = d.view.axis_info(x).unwrap_or((String::new(), Kind::Number));
                let unit = split_unit(&name).1;
                let rate = if kind.is_time() || unit == "s" { Some(1.0 / c.step) } else { (unit == "ms").then(|| 1000.0 / c.step) };
                let rate = rate.map_or(String::new(), |r| format!(", das sind {} Hz", short(r)));
                ui.label(format!("{name}: Abstand {}{rate}", short(c.step)));
                let mut bad = vec![];
                if c.uneven > 0.001 {
                    bad.push(format!("{} % der Abstände weichen um mehr als 10 % ab", short((c.uneven * 1000.0).round() / 10.0)));
                }
                if c.back > 0 {
                    bad.push(format!("läuft {}-mal zurück", thousands(c.back as u64)));
                }
                if c.same > 0 {
                    bad.push(format!("{}-mal derselbe Wert zweimal nacheinander", thousands(c.same as u64)));
                }
                if bad.is_empty() && c.gaps.is_empty() {
                    kit::note(ui, "Gleichmäßig und ohne Lücken");
                } else if !bad.is_empty() {
                    kit::warn(ui, bad.join(", "));
                }
                if let Some((at, n)) = c.gaps.iter().max_by_key(|g| g.1) {
                    kit::row(ui, |ui| {
                        kit::warn(ui, format!("{} Lücken, die größte hat etwa {} Werte", thousands(c.gaps.len() as u64), thousands(*n)));
                        if let (Axis::Col(s), true) = (x, ui.button("Zeigen").clicked()) {
                            act = d.view.col_pos(s).map(|c| Act::Column(d.id, d.view.fmt.data_start + *at as u64, c));
                        }
                    });
                }
            }
        }
        ui.separator();
        kit::check_row(ui, &mut self.only_odd, "Nur auffällige Spalten", "Blendet Spalten ohne Befund aus.");
        const W: [f32; 5] = [72.0, 96.0, 96.0, 96.0, 96.0];
        let heads = ["fehlend", "Minimum", "Maximum", "Mittelwert", "Std.-Abw."];
        let line = |ui: &mut Ui, name: &str, cells: &[String], note: &str, strong: bool| -> egui::Response {
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), kit::ROW - 2.0), if strong { Sense::hover() } else { Sense::click() });
            if resp.hovered() && !strong {
                ui.painter().rect_filled(r, 2.0, kit::of(ui).hover);
            }
            let font = if strong { kit::bold(12.5) } else { egui::FontId::proportional(12.5) };
            let ink = ui.visuals().text_color();
            let rest = r.width() - W.iter().sum::<f32>();
            let first = (rest * 0.42).max(90.0);
            let put = |x: f32, w: f32, right: bool, t: &str, c| {
                let t = kit::clip(ui, t, w - 8.0, font.clone(), false);
                let (x, a) = if right { (x + w - 4.0, egui::Align2::RIGHT_CENTER) } else { (x + 4.0, egui::Align2::LEFT_CENTER) };
                ui.painter().text(egui::pos2(x, r.center().y), a, t, font.clone(), c);
            };
            put(r.min.x, first, false, name, ink);
            let mut at = r.min.x + first;
            for (t, w) in cells.iter().zip(W) {
                put(at, w, true, t, ink);
                at += w;
            }
            put(at + 8.0, r.max.x - at - 8.0, false, note, if strong { ink } else { ui.visuals().warn_fg_color });
            resp
        };
        line(ui, "Spalte", &heads.map(str::to_owned), "Befund", true);
        let rows: Vec<_> = f.rows.iter().filter(|r| !self.only_odd || !r.2.notes().is_empty()).collect();
        let h = kit::stretch(ui, "pruefen", (rows.len() as f32 * kit::ROW).clamp(60.0, 260.0));
        let list = egui::ScrollArea::vertical().id_salt("pruefen").max_height(h).min_scrolled_height(h).auto_shrink(false);
        let out = list.show_rows(ui, kit::ROW - 2.0, rows.len(), |ui, r| {
            for (c, name, k) in &rows[r] {
                let note = k.notes().join(", ");
                let some = k.missing < k.n;
                let v = |v: f64| if some { short(v) } else { String::new() };
                let cells = [thousands(k.missing as u64), v(k.min), v(k.max), v(k.mean), v(k.std)];
                let hint = if note.is_empty() { format!("{name}\nAnklicken zeigt die Spalte in der Tabelle.") } else { format!("{name}\n{note}\nAnklicken zeigt die Stelle in der Tabelle.") };
                if line(ui, name, &cells, &note, false).on_hover_text(hint).clicked() {
                    let at = k.clipped.unwrap_or(if note.is_empty() { (0, 0) } else { k.stuck }).0;
                    act = Some(Act::Column(d.id, d.view.fmt.data_start + at as u64, *c));
                }
            }
        });
        ui.separator();
        let bottom = out.inner_rect.bottom();
        let hint = "Legt eine neue Tabelle mit allen Kennwerten an, zum Speichern oder Vergleichen.";
        if kit::buttons(ui, &[("Befund als Tabelle öffnen", hint, true)]).is_some() {
            let mut t = String::from("Spalte;Werte;fehlend;Minimum;Maximum;Mittelwert;Standardabweichung;Befund\n");
            for (_, name, k) in &f.rows {
                t += &format!(
                    "{};{};{};{};{};{};{};{}\n",
                    field(name),
                    k.n,
                    k.missing,
                    full(k.min),
                    full(k.max),
                    full(k.mean),
                    full(k.std),
                    field(&k.notes().join(", "))
                );
            }
            act = Some(Act::Open(format!("{} Befund.csv", stem(&d.name)), t));
        }
        kit::stretched(ui, "pruefen", bottom);
        act
    }
}

/// Name ohne Endung
fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |n| n.0)
}

// ---- Mittelkurve und Kennlinie -----------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tab {
    Mean,
    Line,
}

enum Out {
    Mean(Mean),
    Line(Box<Characteristic>),
}

/// Fenster „Kurven auswerten“
pub struct Trials {
    pub tab: Tab,
    /// Kurven, die nicht mitzählen
    off: std::collections::HashSet<u64>,
    /// Hinweg und Rückweg getrennt; ohne Angabe richtet es sich nach den Kurven
    split: Option<bool>,
    n: usize,
    model: Model,
    key: String,
    job: Option<Job<Result<Out, String>>>,
    out: Option<Result<Out, String>>,
    thin: Vec<Vec<[f64; 2]>>,
}

const MODELS: [(Model, &str, &str); 3] = [
    (Model::Linear, "Linear", "Größe = a + b · Signal. Reicht für die meisten Sensoren."),
    (Model::Quadratic, "Quadratisch", "Gleicht eine gekrümmte Kennlinie aus."),
    (Model::Cubic, "Kubisch", "Für stärker gekrümmte Kennlinien. Außerhalb des Messbereichs unbrauchbar."),
];

impl Trials {
    /// Zählt anfangs die Kurven mit, die dieselbe Spalte zeigen wie die gewählte.
    pub fn new(list: &[Sample], selected: Option<u64>) -> Self {
        let like = list.iter().find(|s| Some(s.id) == selected).or(list.first()).map(|s| (s.name.clone(), s.x_name.clone()));
        let off = list.iter().filter(|s| like.as_ref().is_some_and(|l| *l != (s.name.clone(), s.x_name.clone()))).map(|s| s.id).collect();
        Self { tab: Tab::Mean, off, split: None, n: 500, model: Model::Linear, key: String::new(), job: None, out: None, thin: vec![] }
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    #[cfg(test)]
    pub fn line(&self) -> Option<&Characteristic> {
        match self.out.as_ref()? {
            Ok(Out::Line(c)) => Some(c),
            _ => None,
        }
    }

    pub fn show(&mut self, ctx: &Context, list: &[Sample], docs: &[&Document]) -> Option<Act> {
        let on: Vec<&Sample> = list.iter().filter(|s| !self.off.contains(&s.id)).collect();
        let split = self.split.unwrap_or_else(|| on.iter().any(|s| !s.sorted));
        let key = format!(
            "{:?} {split} {} {:?} {:?}",
            self.tab,
            self.n,
            self.model,
            on.iter().map(|s| (s.id, s.x.as_ptr() as usize, s.y.as_ptr() as usize, s.dx.to_bits(), s.dy.to_bits())).collect::<Vec<_>>()
        );
        if key != self.key {
            (self.key, self.out, self.job) = (key, None, None);
            let moved = |s: &Sample| s.x.iter().zip(s.y.iter()).map(|(x, y)| [x + s.dx, y + s.dy]).collect::<Vec<_>>();
            self.thin = on.iter().map(|s| thin(moved(s).into_iter())).collect();
            let data: Vec<_> = on.iter().map(|s| (s.x.clone(), s.y.clone(), s.dx, s.dy)).collect();
            let (tab, n, model) = (self.tab, self.n, self.model);
            if !data.is_empty() {
                self.job = Some(Job::spawn("Kurven auswerten", move |_| {
                    let at = |v: &[f64], d: f64| v.iter().map(|v| v + d).collect::<Vec<f64>>();
                    let data: Vec<(Vec<f64>, Vec<f64>)> = data.iter().map(|(x, y, dx, dy)| (at(x, *dx), at(y, *dy))).collect();
                    let refs: Vec<(&[f64], &[f64])> = data.iter().map(|d| (&d.0[..], &d.1[..])).collect();
                    match tab {
                        Tab::Mean => study::mean(&refs, n, split).map(Out::Mean),
                        Tab::Line => study::characteristic(&refs, split, model).map(|c| Out::Line(Box::new(c))),
                    }
                }));
            }
        }
        match self.job.as_ref().map(Job::poll) {
            Some(Poll::Ready(r)) => (self.job, self.out) = (None, Some(r)),
            Some(Poll::Failed) => (self.job, self.out) = (None, Some(Err("Die Auswertung ist fehlgeschlagen.".into()))),
            Some(_) => ctx.request_repaint_after(std::time::Duration::from_millis(50)),
            None => {}
        }
        let (mut keep, mut act) = (true, None);
        kit::window(ctx, "Kurven auswerten", 700.0).resizable(true).open(&mut keep).show(ctx, |ui| act = self.ui(ui, list, &on, split, docs));
        if keep { act } else { Some(Act::Close) }
    }

    fn ui(&mut self, ui: &mut Ui, list: &[Sample], on: &[&Sample], split: bool, docs: &[&Document]) -> Option<Act> {
        kit::choice(ui, &mut self.tab, &[
            (Tab::Mean, "Mittelkurve", "Mittelt Wiederholungen desselben Versuchs und zeigt, wie stark sie streuen."),
            (Tab::Line, "Kennlinie", "Empfindlichkeit, Linearität, Hysterese und Wiederholbarkeit eines Sensors gegen eine bekannte Größe"),
        ]);
        kit::note(ui, match self.tab {
            Tab::Mean => "Mittelwert und Streuung der gewählten Kurven an gemeinsamen Stellen, auch wenn sie verschieden dicht abgetastet sind.",
            Tab::Line => "X ist die bekannte Größe, zum Beispiel die Kraft der Prüfmaschine, Y das Signal des Sensors.",
        });
        egui::ScrollArea::vertical().id_salt("auswerten").max_height(112.0).auto_shrink([false, true]).show(ui, |ui| {
            for s in list {
                let mut v = !self.off.contains(&s.id);
                if kit::check_row(ui, &mut v, &format!("{} · {}", s.name, s.file), "Angehakt: Diese Kurve zählt in der Auswertung mit.").changed() {
                    if v { self.off.remove(&s.id) } else { self.off.insert(s.id) };
                }
            }
        });
        let mut both = split;
        let hint = "Trennt die Kurve dort, wo X umkehrt, etwa Belasten und Entlasten. Ohne Trennung würde beides gemittelt.";
        if kit::check_row(ui, &mut both, "Hinweg und Rückweg getrennt", hint).changed() {
            self.split = Some(both);
        }
        match self.tab {
            Tab::Mean => {
                kit::prop_w(ui, 130.0, "Stützstellen", "An so vielen gleichmäßig verteilten Stellen wird gemittelt.", |ui| {
                    kit::wide(ui, super::num(&mut self.n).range(10..=100_000))
                });
            }
            Tab::Line => {
                kit::prop_w(ui, 130.0, "Umrechnung", "Form der Gleichung, die aus dem Signal die Größe berechnet", |ui| kit::choice(ui, &mut self.model, &MODELS));
            }
        }
        let Some(first) = on.first() else {
            kit::warn(ui, "Hake mindestens eine Kurve an.");
            return None;
        };
        if on.iter().any(|s| s.x_name != first.x_name) {
            kit::warn(ui, "Die Kurven haben verschiedene X-Achsen. Das Ergebnis ist nur sinnvoll, wenn beide dasselbe bedeuten.");
        }
        match &self.out {
            None => {
                kit::row(ui, |ui| {
                    ui.spinner();
                    ui.label("wird gerechnet …");
                });
                None
            }
            Some(Err(e)) => {
                kit::error(ui, e);
                None
            }
            Some(Ok(Out::Mean(m))) => self.mean_ui(ui, m, first, split),
            Some(Ok(Out::Line(c))) => line_ui(ui, c, on, docs),
        }
    }

    fn mean_ui(&self, ui: &mut Ui, m: &Mean, s: &Sample, split: bool) -> Option<Act> {
        let dark = ui.visuals().dark_mode;
        let kind = s.x_kind;
        let weak = ui.visuals().weak_text_color().gamma_multiply(0.5);
        plot(ui, "mittel", &self.key, kind, &s.x_name, &s.y_name).show(ui, |p| {
            for l in &self.thin {
                p.line(Line::new("", PlotPoints::new(l.clone())).color(weak).width(1.0));
            }
            for (k, b) in m.bands.iter().enumerate() {
                let ink = colors::series(k, dark);
                if m.curves > 1 {
                    let edge = |f: f64| -> Vec<f64> { b.mean.iter().zip(&b.std).map(|(m, s)| m + f * s).collect() };
                    if edge(1.0).iter().all(|v| v.is_finite()) {
                        p.add(FilledArea::new("", &m.x, &edge(-1.0), &edge(1.0)).fill_color(ink.gamma_multiply(0.25)));
                    }
                }
                p.line(Line::new("", PlotPoints::new(points(&m.x, &b.mean))).color(ink).width(2.2));
            }
        });
        ways_legend(ui, split, "Mittelkurve");
        if m.curves > 1 {
            let worst = m.bands.iter().flat_map(|b| b.std.iter()).copied().filter(|v| v.is_finite()).fold(0.0, f64::max);
            kit::note(ui, format!("Das Band zeigt ± eine Standardabweichung aus {} Kurven. Größte Streuung: {}", m.curves, short(worst)));
        } else {
            kit::note(ui, "Für die Streuung braucht es mindestens zwei Kurven.");
        }
        ui.separator();
        let hint = "Legt eine neue Tabelle mit Mittelwert, Standardabweichung, Minimum und Maximum an. Sie lässt sich zeichnen, speichern und weiterverarbeiten.";
        kit::buttons(ui, &[("Mittelkurve als Tabelle öffnen", hint, true)])?;
        Some(Act::Open(format!("{} Mittelkurve.csv", split_unit(&s.name).0), mean_text(m, s)))
    }
}

fn points(x: &[f64], y: &[f64]) -> Vec<[f64; 2]> {
    x.iter().zip(y).map(|(x, y)| [*x, *y]).collect()
}

fn plot<'a>(ui: &Ui, id: &str, key: &str, kind: Kind, x: &str, y: &str) -> Plot<'a> {
    Plot::new((id.to_owned(), key.to_owned()))
        .height(210.0)
        .width(ui.available_width())
        .grid_color(grid_color(ui.visuals().dark_mode))
        .allow_scroll(false)
        .x_axis_label(x.to_owned())
        .y_axis_label(y.to_owned())
        .y_axis_min_width(56.0)
        .x_axis_formatter(move |m, r| fmt_mark(m, r, kind, short))
        .y_axis_formatter(|m, _| short(m.value))
}

fn ways_legend(ui: &mut Ui, split: bool, one: &str) {
    let dark = ui.visuals().dark_mode;
    kit::row(ui, |ui| {
        for (k, n) in (if split { vec!["Hinweg", "Rückweg"] } else { vec![one] }).into_iter().enumerate() {
            kit::swatch(ui, colors::series(k, dark));
            ui.label(n);
            ui.add_space(8.0);
        }
    });
}

fn mean_text(m: &Mean, s: &Sample) -> String {
    let tags: &[&str] = if m.bands.len() > 1 { &[" Hinweg", " Rückweg"] } else { &[""] };
    let (name, unit) = split_unit(&s.y_name);
    let unit = if unit.is_empty() { unit } else { format!(" [{unit}]") };
    let mut t = field(&s.x_name);
    for tag in tags {
        for what in ["", " Std.-Abw.", " Minimum", " Maximum"] {
            t += &format!(";{}", field(&format!("{name}{what}{tag}{unit}")));
        }
    }
    t.push('\n');
    for i in 0..m.x.len() {
        t += &if s.x_kind.is_time() { fmt_time(m.x[i], 1e-3) } else { full(m.x[i]) };
        for b in &m.bands {
            for v in [&b.mean, &b.std, &b.min, &b.max] {
                t.push(';');
                t += &full(v[i]);
            }
        }
        t.push('\n');
    }
    t
}

fn line_ui(ui: &mut Ui, c: &Characteristic, on: &[&Sample], docs: &[&Document]) -> Option<Act> {
    let s = on[0];
    let dark = ui.visuals().dark_mode;
    let (size, size_unit) = split_unit(&s.x_name);
    let signal_unit = split_unit(&s.y_name).1;
    let of = |v: f64, unit: &str| if unit.is_empty() { short(v) } else { format!("{} {unit}", short(v)) };
    let per = match (signal_unit.as_str(), size_unit.as_str()) {
        ("", "") => String::new(),
        ("", b) => format!(" je {b}"),
        (a, "") => format!(" {a}"),
        (a, b) => format!(" {a}/{b}"),
    };
    let share = |v: f64| format!("{} % der Spanne", short((v * 1000.0).round() / 1000.0));
    let deviation = |b: &study::Band| -> Vec<[f64; 2]> { c.mean.x.iter().zip(&b.mean).map(|(x, y)| [*x, (y - c.line.at(*x)) / c.span * 100.0]).collect() };
    let key = format!("{:?}{:?}", c.line, c.mean.curves);
    plot(ui, "kennlinie", &key, s.x_kind, &s.x_name, "Abweichung [%]").height(170.0).show(ui, |p| {
        p.hline(HLine::new("", 0.0).color(kit_line(dark)).width(1.0));
        for (k, b) in c.mean.bands.iter().enumerate() {
            p.line(Line::new("", PlotPoints::new(deviation(b))).color(colors::series(k, dark)).width(2.0));
        }
    });
    ways_legend(ui, c.mean.bands.len() > 1, "Mittel der Kurven");
    kit::note(ui, "Abstand von der Ausgleichsgeraden in Prozent der Spanne");
    let mut rows = vec![
        ("Bereich", format!("{} bis {}", short(c.range.0), of(c.range.1, &size_unit))),
        ("Empfindlichkeit", format!("{}{per}", super::chart::fmt_num(c.slope))),
        ("Nullpunkt", of(c.zero, &signal_unit)),
        ("Linearitätsabweichung", share(c.linearity)),
    ];
    rows.extend(c.hysteresis.map(|h| ("Hysterese", share(h))));
    rows.extend(c.repeat.map(|r| ("Wiederholbarkeit", share(r))));
    rows.push(("Fehler nach Umrechnung", format!("Streuung {}, höchstens {}", of(c.error.0, &size_unit), of(c.error.1, &size_unit))));
    for (n, v) in &rows {
        kit::value(ui, n, v);
    }
    let hint = "Linearitätsabweichung: größter Abstand des Mittels von der Ausgleichsgeraden.\nHysterese: größter Abstand zwischen Hinweg und Rückweg.\n\
                Wiederholbarkeit: größte Standardabweichung zwischen den Kurven.\nSpanne: Änderung des Signals über den ausgewerteten Bereich.";
    ui.label(RichText::new("Wie wird gerechnet?").size(12.5).underline()).on_hover_text(hint);
    ui.separator();
    let d = docs.iter().find(|d| d.id == s.doc);
    let col = d.and_then(|d| d.view.col_pos(s.col).map(|c| (*d, c)));
    let formula = col.map(|(d, at)| convert(&c.inverse.factors(0.0), &Names::new(&d.view).keys[at]));
    let why = if !s.plain {
        "Geht nur mit unveränderten Werten: Entferne Verschiebung und Vorverarbeitung, oder übernimm sie zuerst als neue Spalte."
    } else {
        "Rechnet das Signal dieser Datei mit einer Formel in die bekannte Größe um. Die Formel bleibt in der Tabelle sichtbar und änderbar."
    };
    match kit::buttons(ui, &[("Umgerechnete Spalte anlegen", why, s.plain && formula.is_some()), ("Kennwerte als Tabelle öffnen", "Legt eine neue Tabelle mit den Kennwerten und der Gleichung an.", true)])? {
        0 => Some(Act::Formula(s.doc, format!("{size} aus {}", split_unit(&s.name).0), size_unit, formula?)),
        _ => {
            let mut t = String::from("Kennwert;Ergebnis\n");
            t += &format!("Größe;{}\nSignal;{}\n", field(&s.x_name), field(&s.y_name));
            rows.iter().for_each(|(n, v)| t += &format!("{n};{}\n", field(v)));
            t += &format!("Umrechnung;{}\n", field(&convert(&c.inverse.factors(0.0), &s.name)));
            for s in on {
                t += &format!("Datei;{}\n", field(&s.file));
            }
            Some(Act::Open(format!("{} Kennlinie.csv", split_unit(&s.name).0), t))
        }
    }
}

fn kit_line(dark: bool) -> egui::Color32 {
    if dark { egui::Color32::from_gray(0x90) } else { egui::Color32::from_gray(0x70) }
}

/// Gleichung als Formel der Tabelle. Alle Stellen bleiben erhalten, denn große Signale brauchen sie.
fn convert(f: &[f64], name: &str) -> String {
    let mut t = full(f[0]);
    for (k, v) in f.iter().enumerate().skip(1) {
        t += if *v < 0.0 { " - " } else { " + " };
        t += &format!("{} * [{name}]", full(v.abs()));
        if k > 1 {
            t += &format!("^{k}");
        }
    }
    t
}
