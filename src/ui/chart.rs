//! Linien-, Punkt-, Balkendiagramme und Histogramme über mehrere Dateien.

use super::colors;
use crate::core::detect::Kind;
use crate::core::doc::Document;
use crate::core::job::{Job, Poll};
use crate::core::parse::civil_from_days;
use crate::core::view::ColSrc;
use crate::dsp::{self, Step, ZeroRef};
use eframe::egui::{self, Color32, DragValue, Id, Key, Pos2, Rect, RichText, Ui, vec2};
use egui_plot::{Bar, BarChart, CoordinatesFormatter, Corner, GridMark, Legend, Line, Plot, PlotBounds, PlotPoints, Points};
use std::collections::HashMap;
use std::sync::Arc;

type Col = Arc<Vec<f64>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Form {
    Line,
    Scatter,
    Bar,
    Histogram,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum XSource {
    Row,
    Col(ColSrc),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lock {
    Free,
    X,
    Y,
}

/// Positionen der Extremwerte je Block, damit auch sehr lange Kurven flüssig bleiben.
struct Extremes {
    lo: Vec<u32>,
    hi: Vec<u32>,
}

const BLOCK: usize = 256;

pub struct Curve {
    pub x: Col,
    pub y: Col,
    sorted: bool,
    ext: Extremes,
    bounds: Option<[f64; 4]>,
}

impl Curve {
    fn new(x: Col, y: Col) -> Self {
        let mut lo = Vec::with_capacity(y.len() / BLOCK + 1);
        let mut hi = Vec::with_capacity(y.len() / BLOCK + 1);
        for (b, c) in y.chunks(BLOCK).enumerate() {
            let (l, h) = extremes(c, b * BLOCK).map_or((u32::MAX, u32::MAX), |(l, h)| (l as u32, h as u32));
            lo.push(l);
            hi.push(h);
        }
        let mut b = [f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY];
        for (&x, &y) in x.iter().zip(y.iter()).filter(|(x, y)| x.is_finite() && y.is_finite()) {
            b = [b[0].min(x), b[1].max(x), b[2].min(y), b[3].max(y)];
        }
        Self {
            sorted: x.windows(2).all(|w| w[0] <= w[1]),
            ext: Extremes { lo, hi },
            bounds: (b[0] <= b[1]).then_some(b),
            x,
            y,
        }
    }

    /// Positionen von Minimum und Maximum im Bereich `a..b`.
    fn minmax(&self, a: usize, b: usize) -> Option<(usize, usize)> {
        let (fa, fb) = (a.div_ceil(BLOCK), b / BLOCK);
        if fa >= fb {
            return extremes(&self.y[a..b], a);
        }
        let mut best: Option<(usize, usize)> = None;
        let mut join = |e: Option<(usize, usize)>| {
            if let Some((l, h)) = e {
                best = Some(best.map_or((l, h), |(bl, bh)| {
                    (if self.y[l] < self.y[bl] { l } else { bl }, if self.y[h] > self.y[bh] { h } else { bh })
                }));
            }
        };
        join(extremes(&self.y[a..fa * BLOCK], a));
        for k in fa..fb {
            if self.ext.lo[k] != u32::MAX {
                join(Some((self.ext.lo[k] as usize, self.ext.hi[k] as usize)));
            }
        }
        join(extremes(&self.y[fb * BLOCK..b], fb * BLOCK));
        best
    }
}

fn extremes(y: &[f64], off: usize) -> Option<(usize, usize)> {
    let mut r: Option<(usize, usize)> = None;
    for (i, v) in y.iter().enumerate().filter(|(_, v)| v.is_finite()) {
        r = Some(match r {
            None => (i, i),
            Some((l, h)) => (if *v < y[l] { i } else { l }, if *v > y[h] { i } else { h }),
        });
    }
    r.map(|(l, h)| (l + off, h + off))
}

type GeoKey = (usize, [u64; 4], [u64; 2], u32, u32, Form);
type Processed = (Arc<Curve>, Option<String>);

pub struct Series {
    id: u64,
    pub doc: u64,
    col: ColSrc,
    x: XSource,
    pub name: String,
    unit: String,
    x_name: String,
    x_kind: Kind,
    slot: usize,
    visible: bool,
    pub steps: Vec<Step>,
    rate: Option<f64>,
    auto_rate: Option<f64>,
    pub dx: f64,
    pub dy: f64,
    raw: Option<(Col, Col)>,
    raw_rev: u64,
    curve: Option<Arc<Curve>>,
    pub error: Option<String>,
    job: Option<Job<Processed>>,
    stale: bool,
    geo: Option<(GeoKey, Arc<Vec<Vec<[f64; 2]>>>)>,
}

struct Load {
    doc: u64,
    rev: u64,
    cols: Vec<ColSrc>,
    job: Job<Option<Vec<Col>>>,
}

pub struct Chart {
    pub series: Vec<Series>,
    pub form: Form,
    selected: Option<u64>,
    /// Kurven statt Ansicht ziehen
    moving: bool,
    lock: Lock,
    grabbed: Option<u64>,
    stacked: bool,
    markers: bool,
    bins: usize,
    pub default_x: HashMap<u64, XSource>,
    loads: Vec<Load>,
    fit: bool,
    next_id: u64,
    /// Bildschirmbereich für den Bildexport
    pub area: Rect,
}

impl Default for Chart {
    fn default() -> Self {
        Self {
            series: vec![],
            form: Form::Line,
            selected: None,
            moving: false,
            lock: Lock::Free,
            grabbed: None,
            stacked: false,
            markers: false,
            bins: 80,
            default_x: HashMap::new(),
            loads: vec![],
            fit: true,
            next_id: 1,
            area: Rect::NOTHING,
        }
    }
}

/// Was die Anwendung nach dem Zeichnen erledigen soll.
pub enum Request {
    /// Verarbeitete Kurve als neue Spalte in ihre Datei übernehmen
    AddColumn { doc: u64, name: String, unit: String, vals: Vec<f64> },
}

fn fmt_num(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    if !(1e-3..1e7).contains(&v.abs()) {
        return format!("{v:.4e}").replace('.', ",");
    }
    let d = (5 - v.abs().log10().floor() as i32).clamp(0, 8) as usize;
    let s = format!("{v:.d$}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { &s };
    s.replace('.', ",")
}

/// Zeitstempel passend zur Auflösung `step` (Sekunden).
fn fmt_time(t: f64, step: f64) -> String {
    let day = (t / 86400.0).floor();
    let s = t - day * 86400.0;
    let digits = if step < 1.0 { (-step.log10()).ceil().clamp(1.0, 6.0) as usize } else { 0 };
    let scale = 10f64.powi(digits as i32);
    let s = ((s * scale).round() / scale).min(86400.0);
    let (h, m, sec) = ((s / 3600.0) as u32, (s / 60.0) as u32 % 60, s % 60.0);
    let width = if digits > 0 { digits + 3 } else { 2 };
    let clock = format!("{h:02}:{m:02}:{sec:0width$.digits$}").replace('.', ",");
    if day == 0.0 {
        return clock; // reine Uhrzeit ohne Datum
    }
    let (_, mo, d) = civil_from_days(day as i64);
    if step >= 86400.0 { format!("{d:02}.{mo:02}.") } else { format!("{d:02}.{mo:02}. {clock}") }
}

impl Chart {
    pub fn has(&self, doc: u64, col: ColSrc) -> bool {
        self.series.iter().any(|s| s.doc == doc && s.col == col)
    }

    pub fn toggle(&mut self, doc: &Document, col: usize) {
        let src = doc.view.col_src(col);
        if self.has(doc.id, src) {
            self.series.retain(|s| !(s.doc == doc.id && s.col == src));
            return;
        }
        let x = self.default_x.get(&doc.id).copied().unwrap_or_else(|| Self::guess_x(doc));
        self.default_x.insert(doc.id, x);
        // Kleinste freie Farbe: bestehende Kurven behalten ihre.
        let slot = (0..).find(|k| !self.series.iter().any(|s| s.slot == *k)).unwrap();
        let mut s = Series {
            id: self.next_id,
            doc: doc.id,
            col: src,
            x,
            name: doc.view.col_name(col),
            unit: doc.view.col_unit(col),
            x_name: String::new(),
            x_kind: Kind::Number,
            slot,
            visible: true,
            steps: vec![],
            rate: None,
            auto_rate: None,
            dx: 0.0,
            dy: 0.0,
            raw: None,
            raw_rev: 0,
            curve: None,
            error: None,
            job: None,
            stale: false,
            geo: None,
        };
        s.update_x(doc);
        self.next_id += 1;
        self.selected = Some(s.id);
        self.series.push(s);
        self.fit = true;
    }

    /// Erste Spalte als X, wenn sie nach Zeit oder einer stetig steigenden Größe aussieht.
    fn guess_x(doc: &Document) -> XSource {
        let v = &doc.view;
        if v.n_cols() < 2 || v.n_cols() > 200 || v.kind(0) == Kind::Text {
            return XSource::Row;
        }
        let n = v.n_data_rows().min(200);
        let vals: Vec<f64> = (0..n)
            .filter_map(|i| {
                let t = v.cell(v.fmt.data_start + i, 0);
                crate::core::parse::parse_num(t.as_bytes(), v.fmt.decimal)
                    .or_else(|| crate::core::parse::parse_time(t.as_bytes()))
            })
            .collect();
        let rising = vals.len() as u64 == n && n > 2 && vals.windows(2).all(|w| w[0] <= w[1]) && vals[0] < vals[vals.len() - 1];
        if rising { XSource::Col(v.col_src(0)) } else { XSource::Row }
    }

    pub fn set_x(&mut self, doc: &Document, x: XSource) {
        self.default_x.insert(doc.id, x);
        for s in self.series.iter_mut().filter(|s| s.doc == doc.id) {
            s.x = x;
            s.update_x(doc);
            s.raw = None;
        }
        self.fit = true;
    }

    pub fn close_doc(&mut self, id: u64) {
        self.series.retain(|s| s.doc != id);
        self.loads.retain(|l| l.doc != id);
        self.default_x.remove(&id);
    }

    /// Nach dem Speichern wird die Datei neu geöffnet: Kurven auf das neue Dokument umhängen.
    pub fn rebind(&mut self, old: u64, new: &Document, order: &[ColSrc]) {
        let map = |c: ColSrc| order.iter().position(|o| *o == c).map(|i| ColSrc::Orig(i as u32));
        self.loads.retain(|l| l.doc != old);
        self.series.retain_mut(|s| {
            if s.doc != old {
                return true;
            }
            s.doc = new.id;
            s.raw_rev = 0;
            let x = match s.x {
                XSource::Row => Some(XSource::Row),
                XSource::Col(c) => map(c).map(XSource::Col),
            };
            s.x = x.unwrap_or(XSource::Row);
            match map(s.col) {
                Some(c) => {
                    s.col = c;
                    true
                }
                None => false,
            }
        });
        if let Some(x) = self.default_x.remove(&old) {
            let x = match x {
                XSource::Col(c) => map(c).map_or(XSource::Row, XSource::Col),
                x => x,
            };
            self.default_x.insert(new.id, x);
        }
    }

    /// Voreinstellungen für automatische Bildschirmfotos.
    pub fn demo(&mut self, mode: &str) {
        self.stacked = mode == "getrennt";
        if mode == "dunkel" {
            for s in &mut self.series {
                s.steps = vec![Step::Zero(ZeroRef::FirstN(1000)), Step::Lowpass { hz: 5.0, order: 4 }];
            }
        }
    }

    #[cfg(test)]
    pub fn max_y(&self, i: usize) -> Option<f64> {
        self.series[i].curve.as_ref()?.bounds.map(|b| b[3])
    }

    pub fn busy(&self) -> bool {
        !self.loads.is_empty() || self.series.iter().any(|s| s.job.is_some())
    }

    /// Lädt fehlende Spalten und startet die Verarbeitung.
    pub fn update(&mut self, docs: &[&Document]) {
        let mut loads = std::mem::take(&mut self.loads);
        loads.retain(|l| match l.job.poll() {
            Poll::Pending => docs.iter().any(|d| d.id == l.doc && d.revision == l.rev),
            Poll::Failed | Poll::Ready(None) => false,
            Poll::Ready(Some(cols)) => {
                let get = |c: ColSrc| l.cols.iter().position(|x| *x == c).map(|i| cols[i].clone());
                let n = cols.first().map_or(0, |c| c.len());
                let mut rows: Option<Col> = None;
                for s in self.series.iter_mut().filter(|s| s.doc == l.doc && (s.raw.is_none() || s.raw_rev != l.rev)) {
                    let x = match s.x {
                        XSource::Row => {
                            Some(rows.get_or_insert_with(|| Arc::new((1..=n).map(|i| i as f64).collect())).clone())
                        }
                        XSource::Col(c) => get(c),
                    };
                    if let (Some(x), Some(y)) = (x, get(s.col)) {
                        s.auto_rate = dsp::sample_rate(&x);
                        s.raw = Some((x, y));
                        s.raw_rev = l.rev;
                        s.stale = true;
                    }
                }
                false
            }
        });
        self.loads = loads;

        self.series.retain(|s| {
            docs.iter().find(|d| d.id == s.doc).is_some_and(|d| (0..d.view.n_cols()).any(|c| d.view.col_src(c) == s.col))
        });
        for d in docs.iter().filter(|d| d.ready()) {
            if self.loads.iter().any(|l| l.doc == d.id) {
                continue;
            }
            let mut need: Vec<ColSrc> = vec![];
            for s in self.series.iter().filter(|s| s.doc == d.id && (s.raw.is_none() || s.raw_rev != d.revision)) {
                need.push(s.col);
                if let XSource::Col(c) = s.x {
                    need.push(c);
                }
            }
            if need.is_empty() {
                continue;
            }
            need.sort();
            need.dedup();
            let pos: Vec<(ColSrc, usize)> =
                (0..d.view.n_cols()).map(|c| (d.view.col_src(c), c)).filter(|(s, _)| need.contains(s)).collect();
            for s in self.series.iter_mut().filter(|s| s.doc == d.id) {
                if let XSource::Col(c) = s.x {
                    if !pos.iter().any(|p| p.0 == c) {
                        s.x = XSource::Row; // X-Spalte wurde gelöscht
                    }
                }
                if let Some((_, c)) = pos.iter().find(|p| p.0 == s.col) {
                    s.name = d.view.col_name(*c);
                    s.unit = d.view.col_unit(*c);
                }
                s.update_x(d);
            }
            let view = d.view.clone();
            let idx: Vec<usize> = pos.iter().map(|p| p.1).collect();
            self.loads.push(Load {
                doc: d.id,
                rev: d.revision,
                cols: pos.into_iter().map(|p| p.0).collect(),
                job: Job::spawn("Spalten laden", move |p| {
                    view.extract(&idx, p).map(|v| v.into_iter().map(Arc::new).collect())
                }),
            });
        }
        for s in &mut self.series {
            s.update();
        }
    }

    // ---- Bedienfelder ----------------------------------------------------------------

    pub fn toolbar(&mut self, ui: &mut Ui) {
        for (f, n) in [(Form::Line, "Linie"), (Form::Scatter, "Punkte"), (Form::Bar, "Balken"), (Form::Histogram, "Histogramm")] {
            if ui.selectable_label(self.form == f, n).clicked() {
                self.form = f;
                self.fit = true;
            }
        }
        ui.separator();
        if self.form == Form::Histogram {
            ui.label("Klassen");
            ui.add(super::num(&mut self.bins).range(2..=2000));
        } else {
            ui.toggle_value(&mut self.moving, "✋ Kurven verschieben")
                .on_hover_text("Kurve mit der Maus ziehen, um sie auszurichten. Geht auch ohne diesen Schalter mit gedrückter Umschalttaste.");
            if self.moving {
                ui.selectable_value(&mut self.lock, Lock::Free, "frei");
                ui.selectable_value(&mut self.lock, Lock::X, "nur X");
                ui.selectable_value(&mut self.lock, Lock::Y, "nur Y");
            }
        }
        ui.separator();
        if self.form == Form::Line {
            ui.toggle_value(&mut self.markers, "Messpunkte");
        }
        ui.toggle_value(&mut self.stacked, "Getrennt nach Einheit")
            .on_hover_text("Eigenes Diagramm je Einheit mit gemeinsamer X-Achse");
        if ui.button("Alles zeigen").on_hover_text("Auch per Doppelklick ins Diagramm").clicked() {
            self.fit = true;
        }
    }

    pub fn side_panel(&mut self, ui: &mut Ui, docs: &[&Document], dark: bool) -> Option<Request> {
        let mut req = None;
        ui.heading("Kurven");
        if self.series.is_empty() {
            ui.label("Wähle links Spalten aus, um sie zu zeichnen.");
            return None;
        }
        let mut remove = None;
        let many_docs = self.series.iter().any(|s| s.doc != self.series[0].doc);
        egui::ScrollArea::vertical().id_salt("kurven").max_height(ui.available_height() * 0.35).show(ui, |ui| {
            for s in &mut self.series {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), egui::Sense::hover());
                    ui.painter().rect_filled(r, 3.0, colors::series(s.slot, dark));
                    ui.checkbox(&mut s.visible, "").on_hover_text("Anzeigen");
                    let mut label = s.name.clone();
                    if many_docs {
                        if let Some(d) = docs.iter().find(|d| d.id == s.doc) {
                            label += &format!(" · {}", d.name);
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("✕").on_hover_text("Entfernen").clicked() {
                            remove = Some(s.id);
                        }
                        if s.job.is_some() || s.curve.is_none() {
                            ui.spinner();
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let l = ui.add(egui::Button::selectable(self.selected == Some(s.id), label).truncate());
                            if l.clicked() {
                                self.selected = Some(s.id);
                            }
                        });
                    });
                });
            }
        });
        if let Some(id) = remove {
            self.series.retain(|s| s.id != id);
        }
        if self.series.len() > 8 {
            ui.label(RichText::new("Ab 9 Kurven wiederholen sich Farben.").weak());
        }
        ui.separator();
        let Some(i) = self.series.iter().position(|s| Some(s.id) == self.selected) else {
            ui.label("Wähle eine Kurve, um sie zu bearbeiten.");
            return None;
        };

        egui::ScrollArea::vertical().id_salt("eigenschaften").show(ui, |ui| {
            ui.label(RichText::new("Lage").strong());
            let others: Vec<(u64, String)> =
                self.series.iter().filter(|o| o.id != self.series[i].id).map(|o| (o.id, o.name.clone())).collect();
            let s = &mut self.series[i];
            let (wx, wy) = s.curve.as_ref().and_then(|c| c.bounds).map_or((1.0, 1.0), |b| (b[1] - b[0], b[3] - b[2]));
            egui::Grid::new("lage").num_columns(3).show(ui, |ui| {
                for (n, v, w) in [("ΔX", &mut s.dx, wx), ("ΔY", &mut s.dy, wy)] {
                    ui.label(n);
                    ui.add(super::num(v).speed((w / 1000.0).max(1e-9)).max_decimals(6));
                    if ui.small_button("⟲").on_hover_text("Auf 0 zurücksetzen").clicked() {
                        *v = 0.0;
                    }
                    ui.end_row();
                }
            });
            ui.horizontal_wrapped(|ui| {
                if let Some(c) = s.curve.clone() {
                    if ui.button("X-Anfang auf 0").clicked() {
                        s.dx = -c.x.iter().copied().find(|v| v.is_finite()).unwrap_or(0.0);
                    }
                    if ui.button("Y-Anfang auf 0").clicked() {
                        s.dy = -c.y.iter().copied().find(|v| v.is_finite()).unwrap_or(0.0);
                    }
                }
            });
            if !others.is_empty() {
                let mut target = None;
                ui.menu_button("Ausrichten an …", |ui| {
                    for (id, name) in &others {
                        ui.menu_button(name, |ui| {
                            for (n, x, y) in [("in X und Y", true, true), ("nur in X", true, false), ("nur in Y", false, true)] {
                                if ui.button(n).clicked() {
                                    target = Some((*id, x, y));
                                }
                            }
                        });
                    }
                })
                .response
                .on_hover_text("Findet die Verschiebung, bei der sich die Kurvenformen am besten decken.");
                if let Some((id, x, y)) = target {
                    self.align(i, id, x, y);
                }
            }
            ui.separator();

            let s = &mut self.series[i];
            ui.label(RichText::new("Vorverarbeitung").strong());
            if steps_ui(ui, &mut s.steps) {
                s.stale = true;
            }
            if s.steps.iter().any(Step::needs_rate) {
                ui.horizontal(|ui| {
                    ui.label("Abtastrate");
                    let mut auto = s.rate.is_none();
                    if ui.checkbox(&mut auto, "aus X").changed() {
                        s.rate = if auto { None } else { Some(s.auto_rate.unwrap_or(1000.0)) };
                        s.stale = true;
                    }
                    match &mut s.rate {
                        Some(r) => s.stale |= ui.add(super::num(r).speed(1.0).range(1e-9..=1e12).suffix(" Hz")).changed(),
                        None => {
                            ui.label(s.auto_rate.map_or("unbekannt".into(), |r| format!("{} je X-Einheit", fmt_num(r))));
                        }
                    }
                });
                if s.x == XSource::Row {
                    ui.label(RichText::new("X ist die Zeilennummer: Frequenzen gelten je Zeile, sofern du keine Abtastrate angibst.").weak());
                }
            }
            if let Some(e) = &s.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            let steps = s.steps.clone();
            ui.horizontal_wrapped(|ui| {
                if !steps.is_empty() && others.iter().any(|_| true) && ui.button("Auf alle Kurven anwenden").clicked() {
                    for o in &mut self.series {
                        o.steps = steps.clone();
                        o.stale = true;
                    }
                }
                let s = &self.series[i];
                if let Some(c) = &s.curve {
                    let changed = !s.steps.is_empty() || s.dy != 0.0;
                    let b = ui.add_enabled(changed && s.error.is_none(), egui::Button::new("Als neue Spalte übernehmen"));
                    if b.on_hover_text("Schreibt das Ergebnis samt ΔY in die Tabelle. ΔX bleibt eine reine Anzeigeoption.").clicked() {
                        req = Some(Request::AddColumn {
                            doc: s.doc,
                            name: format!("{} (bearbeitet)", s.name),
                            unit: s.unit.clone(),
                            vals: c.y.iter().map(|v| v + s.dy).collect(),
                        });
                    }
                }
            });
            ui.separator();
            let s = &self.series[i];
            if let Some(c) = &s.curve {
                ui.label(RichText::new("Kennwerte").strong());
                let (mut n, mut mean, mut m2) = (0.0, 0.0, 0.0);
                let key = Id::unique(("kennwerte", Arc::as_ptr(c) as usize));
                let stats: [f64; 3] = ui.data(|d| d.get_temp(key)).unwrap_or_else(|| {
                    for v in c.y.iter().filter(|v| v.is_finite()) {
                        n += 1.0;
                        let d = v - mean;
                        mean += d / n;
                        m2 += d * (v - mean);
                    }
                    [n, mean, (m2 / (n - 1.0).max(1.0)).sqrt()]
                });
                ui.data_mut(|d| d.insert_temp(key, stats));
                if let Some(b) = c.bounds {
                    egui::Grid::new("kenn").num_columns(2).show(ui, |ui| {
                        for (k, v) in [
                            ("Anzahl", stats[0]),
                            ("Minimum", b[2] + s.dy),
                            ("Maximum", b[3] + s.dy),
                            ("Mittelwert", stats[1] + s.dy),
                            ("Standardabw.", stats[2]),
                        ] {
                            ui.label(k);
                            ui.monospace(fmt_num(v));
                            ui.end_row();
                        }
                    });
                } else {
                    ui.label("Die Spalte enthält keine Zahlen.");
                }
            }
        });
        req
    }

    fn align(&mut self, i: usize, reference: u64, in_x: bool, in_y: bool) {
        let Some(r) = self.series.iter().find(|s| s.id == reference) else { return };
        let (Some(a), Some(b)) = (r.curve.clone(), self.series[i].curve.clone()) else { return };
        let (rx, ry) = (r.dx, r.dy);
        let s = &mut self.series[i];
        s.error = None;
        if in_x {
            match dsp::align_x(&a.x, &a.y, &b.x, &b.y) {
                Some(dx) => s.dx = dx + rx,
                None => {
                    s.error = Some("Ausrichten braucht bei beiden Kurven steigende X-Werte.".into());
                    return;
                }
            }
        }
        if in_y {
            match dsp::align_y(&a.x, &a.y, &b.x, &b.y, s.dx - rx) {
                Some(dy) => s.dy = dy + ry,
                None => s.error = Some("Die Kurven überlappen sich in X nicht.".into()),
            }
        }
        self.fit = true;
    }

    // ---- Diagramm --------------------------------------------------------------------

    pub fn show(&mut self, ui: &mut Ui, docs: &[&Document], dark: bool) {
        self.area = ui.available_rect_before_wrap();
        if self.series.is_empty() {
            ui.centered_and_justified(|ui| ui.label("Wähle links eine oder mehrere Spalten aus."));
            return;
        }
        let mut groups: Vec<Vec<usize>> = vec![];
        for (i, s) in self.series.iter().enumerate().filter(|(_, s)| s.visible) {
            match groups.iter_mut().find(|g| !self.stacked || self.series[g[0]].unit == s.unit) {
                Some(g) => g.push(i),
                None => groups.push(vec![i]),
            }
        }
        let n = groups.len().max(1);
        let h = (ui.available_height() - 4.0 * (n - 1) as f32) / n as f32;
        let fit = std::mem::take(&mut self.fit);
        // Bis alle Kurven da sind, weiter einpassen.
        if fit && self.series.iter().any(|s| s.visible && s.curve.is_none()) {
            self.fit = true;
        }
        let many_docs = self.series.iter().any(|s| s.doc != self.series[0].doc);
        for (k, g) in groups.iter().enumerate() {
            self.plot(ui, docs, dark, g, k, n, h, fit, many_docs);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn plot(&mut self, ui: &mut Ui, docs: &[&Document], dark: bool, group: &[usize], k: usize, n: usize, h: f32, fit: bool, many_docs: bool) {
        let form = self.form;
        let hist = form == Form::Histogram;
        let shift = ui.input(|i| i.modifiers.shift);
        let moving = (self.moving || shift) && !hist;
        let first = &self.series[group[0]];
        let same = |f: &dyn Fn(&Series) -> &str| {
            let a = f(first).to_owned();
            group.iter().all(|&i| f(&self.series[i]) == a).then_some(a)
        };
        let axis = |name: String, unit: &str| if unit.is_empty() { name } else { format!("{name} [{unit}]") };
        let y_name = if group.len() == 1 { first.name.clone() } else { String::new() };
        let y_unit = same(&|s| &s.unit).unwrap_or_default();
        let y_label = if y_name.is_empty() && !y_unit.is_empty() { format!("[{y_unit}]") } else { axis(y_name, &y_unit) };
        let x_label = same(&|s| &s.x_name).unwrap_or_else(|| "X".into());
        let time = !hist && group.iter().all(|&i| self.series[i].x_kind == Kind::Time);

        let id = ui.scope_id().with(("diagramm", k, hist));
        let fmt_x = move |v: f64, step: f64| if time { fmt_time(v, step) } else { fmt_num(v) };
        let mut plot = Plot::new(id)
            .id(id)
            .height(h)
            .allow_drag(!moving)
            .allow_axis_zoom_drag(true)
            .x_axis_label(if hist { y_label.clone() } else if k + 1 == n { x_label } else { String::new() })
            .y_axis_label(if hist { "Anzahl".to_owned() } else { y_label })
            .x_axis_formatter(move |m: GridMark, _: &_| fmt_x(m.value, m.step_size))
            .y_axis_formatter(|m: GridMark, _: &_| fmt_num(m.value))
            .y_axis_min_width(52.0)
            .grid_color(grid_color(dark))
            .label_formatter(move |p| match p {
                egui_plot::HoverPosition::NearDataPoint { plot_name, position, .. } => {
                    Some(format!("{plot_name}\nX: {}\nY: {}", fmt_x(position.x, 0.001), fmt_num(position.y)))
                }
                egui_plot::HoverPosition::Elsewhere { .. } => None,
            })
            .coordinates_formatter(
                Corner::LeftBottom,
                CoordinatesFormatter::new(move |p, _| format!("X {}   Y {}", fmt_x(p.x, 0.001), fmt_num(p.y))),
            );
        if group.len() > 1 {
            plot = plot.legend(Legend::default().position(Corner::RightTop));
        }
        if n > 1 && !hist {
            plot = plot.link_axis(ui.scope_id().with("x"), [true, false]).link_cursor(ui.scope_id().with("x"), [true, false]);
        }
        let bins = self.bins;
        let markers = self.markers;
        let selected = self.selected;
        let series = &mut self.series;
        let out = plot.show(ui, |pui| {
            let px = pui.transform().frame().size();
            let mut bounds = pui.plot_bounds();
            if fit {
                if let Some(b) = fit_bounds(group.iter().map(|&i| &series[i]), form) {
                    // Bei gekoppelter X-Achse gilt der Bereich aller Diagramme.
                    let mut b = b;
                    if n > 1 && !hist {
                        if let Some(all) = fit_bounds(series.iter().filter(|s| s.visible), form) {
                            (b[0], b[1]) = (all[0], all[1]);
                        }
                    }
                    if hist {
                        pui.set_auto_bounds(true);
                    } else {
                        bounds = PlotBounds::from_min_max([b[0], b[2]], [b[1], b[3]]);
                        pui.set_plot_bounds(bounds);
                    }
                }
            }
            for &i in group {
                let s = &mut series[i];
                let color = colors::series(s.slot, dark);
                let mut name = s.name.clone();
                if many_docs {
                    if let Some(d) = docs.iter().find(|d| d.id == s.doc) {
                        name += &format!(" · {}", d.name);
                    }
                }
                let Some(c) = s.curve.clone() else { continue };
                if c.bounds.is_none() {
                    continue;
                }
                if hist {
                    histogram(pui, &c, s.dy, bins, &name, color, s.id);
                    continue;
                }
                let geo = s.geometry(&c, &bounds, px, form);
                let hl = selected == Some(s.id) && group.len() > 1;
                match form {
                    Form::Line => {
                        for part in geo.iter() {
                            let w = if hl { 2.5 } else { 1.8 };
                            if part.len() > 1 {
                                let pts = PlotPoints::new(part.clone());
                                pui.line(Line::new(name.clone(), pts).id(s.id).color(color).width(w));
                            }
                            if part.len() == 1 || (markers && part.len() < 3000) {
                                let pts = PlotPoints::new(part.clone());
                                pui.points(Points::new(name.clone(), pts).id(s.id).color(color).radius(3.0));
                            }
                        }
                    }
                    Form::Scatter => {
                        for part in geo.iter() {
                            let r = if part.len() < 2000 { 3.5 } else { 1.6 };
                            pui.points(Points::new(name.clone(), PlotPoints::new(part.clone())).id(s.id).color(color).radius(r));
                        }
                    }
                    _ => {
                        let pts = &geo[0];
                        let w = pts.windows(2).map(|w| (w[1][0] - w[0][0]).abs()).filter(|d| *d > 0.0).fold(f64::INFINITY, f64::min);
                        let w = if w.is_finite() { w * 0.85 } else { 0.85 };
                        let bars = pts.iter().map(|p| Bar::new(p[0], p[1]).width(w)).collect();
                        pui.bar_chart(BarChart::new(name, bars).id(s.id).color(color));
                    }
                }
            }
        });
        if out.response.double_clicked() && !moving {
            self.fit = true;
        }

        // Kurven mit der Maus verschieben
        if moving {
            let r = &out.response;
            if r.hovered() || r.dragged() {
                ui.ctx().set_cursor_icon(if r.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
            }
            let t = &out.transform;
            if r.drag_started_by(egui::PointerButton::Primary) {
                let at = ui.input(|i| i.pointer.press_origin());
                self.grabbed = at.and_then(|p| self.nearest(group, t, p));
                if self.grabbed.is_some() {
                    self.selected = self.grabbed;
                }
            }
            if r.dragged_by(egui::PointerButton::Primary) {
                let d = r.drag_delta();
                let v = t.dvalue_dpos();
                if let Some(s) = self.series.iter_mut().find(|s| Some(s.id) == self.grabbed) {
                    if self.lock != Lock::Y {
                        s.dx += d.x as f64 * v[0];
                    }
                    if self.lock != Lock::X {
                        s.dy += d.y as f64 * v[1];
                    }
                }
            }
            // Feinjustierung mit den Pfeiltasten, ein Bildpunkt je Druck
            if r.hovered() {
                let v = t.dvalue_dpos();
                let key = |k| ui.input(|i| i.num_presses(k)) as f64;
                let (kx, ky) = (key(Key::ArrowRight) - key(Key::ArrowLeft), key(Key::ArrowDown) - key(Key::ArrowUp));
                if let Some(s) = self.series.iter_mut().find(|s| Some(s.id) == self.selected) {
                    s.dx += kx * v[0];
                    s.dy += ky * v[1];
                }
            }
        }
        if out.response.drag_stopped() {
            self.grabbed = None;
        }
    }

    /// Kurve, deren gezeichnete Linie dem Zeiger am nächsten liegt.
    fn nearest(&self, group: &[usize], t: &egui_plot::PlotTransform, p: Pos2) -> Option<u64> {
        let dist = |s: &Series| -> f32 {
            let Some((_, geo)) = &s.geo else { return f32::INFINITY };
            let at = |q: &[f64; 2]| t.position_from_point(&egui_plot::PlotPoint::new(q[0], q[1]));
            let mut best = f32::INFINITY;
            for part in geo.iter() {
                for w in part.windows(2) {
                    let (a, b) = (at(&w[0]), at(&w[1]));
                    let ab = b - a;
                    let f = if ab.length_sq() > 0.0 { ((p - a).dot(ab) / ab.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
                    best = best.min((a + ab * f - p).length());
                }
                if let [q] = &part[..] {
                    best = best.min((at(q) - p).length());
                }
            }
            best
        };
        group
            .iter()
            .map(|&i| &self.series[i])
            .map(|s| (dist(s), s.id))
            .filter(|d| d.0.is_finite())
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|d| d.1)
    }
}

impl Series {
    fn update_x(&mut self, doc: &Document) {
        (self.x_name, self.x_kind) = match self.x {
            XSource::Row => ("Zeile".into(), Kind::Number),
            XSource::Col(c) => match (0..doc.view.n_cols()).find(|&i| doc.view.col_src(i) == c) {
                Some(i) => {
                    let (n, u) = (doc.view.col_name(i), doc.view.col_unit(i));
                    (if u.is_empty() { n } else { format!("{n} [{u}]") }, doc.view.kind(i))
                }
                None => ("X".into(), Kind::Number),
            },
        };
    }

    fn update(&mut self) {
        if let Some(j) = &self.job {
            match j.poll() {
                Poll::Pending => {}
                Poll::Ready((c, e)) => {
                    self.curve = Some(c);
                    self.error = e;
                    self.job = None;
                }
                Poll::Failed => {
                    self.error = Some("Verarbeitung fehlgeschlagen".into());
                    self.job = None;
                }
            }
        }
        if self.stale {
            if let Some((x, y)) = self.raw.clone() {
                self.stale = false;
                let steps = self.steps.clone();
                let rate = self.rate.or(self.auto_rate).unwrap_or(f64::NAN);
                self.job = Some(Job::spawn("Kurve berechnen", move |_| {
                    if steps.is_empty() {
                        return (Arc::new(Curve::new(x, y)), None);
                    }
                    let mut v = (*y).clone();
                    match dsp::apply(&x, &mut v, &steps, rate) {
                        Ok(()) => (Arc::new(Curve::new(x, Arc::new(v))), None),
                        Err(e) => (Arc::new(Curve::new(x, y)), Some(e)),
                    }
                }));
            }
        }
    }

    /// Auf die Bildschirmauflösung verdichtete Punkte, zwischengespeichert je Ansicht.
    fn geometry(&mut self, c: &Arc<Curve>, b: &PlotBounds, px: egui::Vec2, form: Form) -> Arc<Vec<Vec<[f64; 2]>>> {
        let (lo, hi) = (b.min(), b.max());
        let key: GeoKey = (
            Arc::as_ptr(c) as usize,
            [lo[0].to_bits(), hi[0].to_bits(), lo[1].to_bits(), hi[1].to_bits()],
            [self.dx.to_bits(), self.dy.to_bits()],
            px.x as u32,
            px.y as u32,
            form,
        );
        if let Some((k, g)) = &self.geo {
            if *k == key {
                return g.clone();
            }
        }
        let g = Arc::new(thin(c, [lo[0], hi[0], lo[1], hi[1]], self.dx, self.dy, px, form));
        self.geo = Some((key, g.clone()));
        g
    }
}

/// Reduziert eine Kurve auf das, was am Bildschirm unterscheidbar ist. Extremwerte bleiben erhalten.
fn thin(c: &Curve, b: [f64; 4], dx: f64, dy: f64, px: egui::Vec2, form: Form) -> Vec<Vec<[f64; 2]>> {
    let (x, y) = (&c.x[..], &c.y[..]);
    let pt = |i: usize| [x[i] + dx, y[i] + dy];
    let w = px.x.max(50.0) as usize;
    if c.sorted && matches!(form, Form::Line | Form::Bar) {
        let i0 = x.partition_point(|&v| v + dx < b[0]).saturating_sub(1);
        let i1 = (x.partition_point(|&v| v + dx <= b[1]) + 1).min(x.len());
        let n = i1.saturating_sub(i0);
        if form == Form::Bar {
            let k = n.div_ceil(w.min(1200)).max(1);
            let bars = (i0..i1).step_by(k).filter_map(|a| {
                let r = a..(a + k).min(i1);
                let (s, m) = r.clone().filter(|&i| y[i].is_finite()).fold((0.0, 0), |(s, m), i| (s + y[i], m + 1));
                (m > 0).then(|| [(x[r.start] + x[r.end - 1]) / 2.0 + dx, s / m as f64 + dy])
            });
            return vec![bars.collect()];
        }
        let mut parts = vec![vec![]];
        if n <= w * 4 {
            for i in i0..i1 {
                if y[i].is_finite() {
                    parts.last_mut().unwrap().push(pt(i));
                } else if !parts.last().unwrap().is_empty() {
                    parts.push(vec![]);
                }
            }
        } else {
            let buckets = w * 3 / 2;
            for k in 0..buckets {
                let (a, e) = (i0 + n * k / buckets, i0 + n * (k + 1) / buckets);
                match c.minmax(a, e) {
                    Some((l, h)) => {
                        let part = parts.last_mut().unwrap();
                        part.push(pt(l.min(h)));
                        if l != h {
                            part.push(pt(l.max(h)));
                        }
                    }
                    None if !parts.last().unwrap().is_empty() => parts.push(vec![]),
                    None => {}
                }
            }
        }
        parts.retain(|p| !p.is_empty());
        return parts;
    }
    let (sx, sy) = (px.x as f64 / (b[1] - b[0]), px.y as f64 / (b[3] - b[2]));
    if form == Form::Scatter {
        // Je 2×2 Bildpunkte genügt ein Punkt.
        let (gw, gh) = ((px.x / 2.0) as usize + 1, (px.y / 2.0) as usize + 1);
        let mut seen = vec![false; gw * gh];
        let mut out = vec![];
        for i in 0..x.len() {
            let p = pt(i);
            let (u, v) = ((p[0] - b[0]) * sx / 2.0, (p[1] - b[2]) * sy / 2.0);
            if u >= 0.0 && v >= 0.0 && u < gw as f64 && v < gh as f64 {
                let k = v as usize * gw + u as usize;
                if !seen[k] {
                    seen[k] = true;
                    out.push(p);
                }
            }
        }
        return vec![out];
    }
    // X nicht sortiert (z. B. Hysterese): Schritte unter einem Bildpunkt zusammenfassen
    let mut parts: Vec<Vec<[f64; 2]>> = vec![vec![]];
    let mut last = [f64::INFINITY; 2];
    for i in 0..x.len() {
        let p = pt(i);
        if !(p[0].is_finite() && p[1].is_finite()) {
            if !parts.last().unwrap().is_empty() {
                parts.push(vec![]);
            }
            continue;
        }
        let part = parts.last_mut().unwrap();
        if part.is_empty() || ((p[0] - last[0]) * sx).abs() >= 0.8 || ((p[1] - last[1]) * sy).abs() >= 0.8 || i + 1 == x.len() {
            part.push(p);
            last = p;
        }
    }
    parts.retain(|p| !p.is_empty());
    parts
}

fn fit_bounds<'a>(series: impl Iterator<Item = &'a Series>, form: Form) -> Option<[f64; 4]> {
    let mut b: Option<[f64; 4]> = None;
    for s in series {
        let Some(c) = s.curve.as_ref().and_then(|c| c.bounds) else { continue };
        let c = [c[0] + s.dx, c[1] + s.dx, c[2] + s.dy, c[3] + s.dy];
        b = Some(b.map_or(c, |b| [b[0].min(c[0]), b[1].max(c[1]), b[2].min(c[2]), b[3].max(c[3])]));
    }
    b.map(|mut b| {
        if form == Form::Bar {
            (b[2], b[3]) = (b[2].min(0.0), b[3].max(0.0));
        }
        let pad = |a: f64, z: f64, f: f64| if z > a { (z - a) * f } else { a.abs().max(1.0) * 0.5 };
        let (px, py) = (pad(b[0], b[1], 0.02), pad(b[2], b[3], 0.06));
        [b[0] - px, b[1] + px, b[2] - py, b[3] + py]
    })
}

fn histogram(pui: &mut egui_plot::PlotUi<'_>, c: &Arc<Curve>, dy: f64, bins: usize, name: &str, color: Color32, id: u64) {
    let Some(b) = c.bounds else { return };
    let w = if b[3] > b[2] { (b[3] - b[2]) / bins as f64 } else { 1.0 };
    let key = Id::unique(("histogramm", Arc::as_ptr(c) as usize, bins));
    let counts: Arc<Vec<u32>> = pui.ctx().data(|d| d.get_temp(key)).unwrap_or_else(|| {
        let mut n = vec![0u32; bins];
        for v in c.y.iter().filter(|v| v.is_finite()) {
            n[(((v - b[2]) / w) as usize).min(bins - 1)] += 1;
        }
        Arc::new(n)
    });
    pui.ctx().data_mut(|d| d.insert_temp(key, counts.clone()));
    let bars = counts
        .iter()
        .enumerate()
        .map(|(i, &n)| Bar::new(b[2] + dy + (i as f64 + 0.5) * w, n as f64).width(w * 0.92))
        .collect();
    pui.bar_chart(BarChart::new(name, bars).id(id).color(color.gamma_multiply(0.85)));
}

fn steps_ui(ui: &mut Ui, steps: &mut Vec<Step>) -> bool {
    let mut changed = false;
    let (mut remove, mut up) = (None, None);
    for (i, s) in steps.iter_mut().enumerate() {
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(format!("{}. {}", i + 1, s.name()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("✕").on_hover_text("Schritt entfernen").clicked() {
                        remove = Some(i);
                    }
                    if i > 0 && ui.small_button("⬆").on_hover_text("Früher ausführen").clicked() {
                        up = Some(i);
                    }
                });
            });
            ui.horizontal_wrapped(|ui| {
                let mut num = |ui: &mut Ui, label: &str, v: &mut usize, lo: usize, hi: usize| {
                    ui.label(label);
                    changed |= ui.add(super::num(v).range(lo..=hi)).changed();
                };
                match s {
                    Step::Zero(z) => {
                        let pick = |z: &ZeroRef| match z {
                            ZeroRef::FirstN(_) => "Erste n Werte",
                            ZeroRef::Range(..) => "X-Bereich",
                            ZeroRef::Mean => "Mittelwert",
                            ZeroRef::Min => "Minimum",
                        };
                        egui::ComboBox::from_id_salt(("null", i)).selected_text(pick(z)).show_ui(ui, |ui| {
                            for o in [ZeroRef::FirstN(100), ZeroRef::Range(0.0, 1.0), ZeroRef::Mean, ZeroRef::Min] {
                                if ui.selectable_label(pick(z) == pick(&o), pick(&o)).clicked() {
                                    *z = o;
                                    changed = true;
                                }
                            }
                        });
                        match z {
                            ZeroRef::FirstN(n) => changed |= ui.add(super::num(n).range(1..=100_000_000)).changed(),
                            ZeroRef::Range(a, b) => {
                                for v in [a, b] {
                                    changed |= ui.add(super::num(v).speed(0.01).max_decimals(6)).changed();
                                }
                            }
                            _ => {}
                        }
                    }
                    Step::MovingAvg(n) | Step::Median(n) => num(ui, "Fenster", n, 1, 1_000_001),
                    Step::SavGol { window, order } => {
                        num(ui, "Fenster", window, 3, 9999);
                        num(ui, "Ordnung", order, 1, 6);
                    }
                    Step::Lowpass { hz, order } | Step::Highpass { hz, order } => {
                        num(ui, "Ordnung", order, 1, 8);
                        ui.label("Grenzfrequenz");
                        changed |= ui.add(freq(hz)).changed();
                    }
                    Step::Bandpass { lo, hi, order } => {
                        num(ui, "Ordnung", order, 1, 8);
                        ui.label("von");
                        changed |= ui.add(freq(lo)).changed();
                        ui.label("bis");
                        changed |= ui.add(freq(hi)).changed();
                    }
                    Step::Scale { factor, offset } => {
                        ui.label("×");
                        changed |= ui.add(super::num(factor).speed(0.01).max_decimals(9)).changed();
                        ui.label("+");
                        changed |= ui.add(super::num(offset).speed(0.01).max_decimals(9)).changed();
                    }
                    Step::Detrend | Step::Derivative | Step::Integral => {}
                }
            });
        });
    }
    if let Some(i) = remove {
        steps.remove(i);
        changed = true;
    }
    if let Some(i) = up {
        steps.swap(i, i - 1);
        changed = true;
    }
    ui.menu_button("➕ Schritt hinzufügen", |ui| {
        for (name, s) in Step::ALL {
            if ui.button(name).clicked() {
                steps.push(s);
                changed = true;
            }
        }
    });
    changed
}

/// Zurückhaltendes Gitter, damit die Daten im Vordergrund stehen.
pub fn grid_color(dark: bool) -> Color32 {
    if dark { Color32::from_gray(0x48) } else { Color32::from_gray(0xd0) }
}

fn freq(v: &mut f64) -> DragValue<'_> {
    let speed = (*v * 0.01).max(1e-6);
    super::num(v).speed(speed).range(1e-9..=1e12).max_decimals(6).suffix(" Hz")
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spitzen_bleiben_beim_ausduennen() {
        let n = 1_000_000;
        let x: Vec<f64> = (0..n).map(|i| i as f64).collect();
        let mut y = vec![0.0; n];
        y[123_457] = 9.0;
        y[700_001] = -7.0;
        y[500_000..510_000].fill(f64::NAN);
        let c = Curve::new(Arc::new(x), Arc::new(y));
        let g = thin(&c, [0.0, n as f64, -10.0, 10.0], 0.0, 0.0, vec2(1000.0, 500.0), Form::Line);
        assert_eq!(g.len(), 2, "Lücke trennt die Linie");
        let all: Vec<_> = g.iter().flatten().collect();
        assert!(all.len() < 4000);
        assert!(all.contains(&&[123_457.0, 9.0]) && all.contains(&&[700_001.0, -7.0]));
        let z = thin(&c, [123_400.0, 123_500.0, -10.0, 10.0], 0.0, 0.0, vec2(1000.0, 500.0), Form::Line);
        assert!((100..110).contains(&z[0].len()));
    }

    #[test]
    fn achsenzeit() {
        let t = crate::core::parse::parse_time(b"2026-12-12 08:05:09.250").unwrap();
        assert_eq!(fmt_time(t, 0.01), "12.12. 08:05:09,25");
        assert_eq!(fmt_time(3661.0, 1.0), "01:01:01");
        assert_eq!(fmt_num(1234.5), "1234,5");
        assert_eq!(fmt_num(1000.0), "1000");
    }
}
