//! Heatmap und 3D-Ansicht einer Datei (Zeile = Profil, Spalte = Position).

use super::colors::Map;
use super::gpu::{Camera, Look, Renderer, Vec3, project};
use crate::core::calc::{letters, parse_range};
use crate::core::detect::Kind;
use crate::core::doc::Document;
use crate::core::grid::{self, Agg, GridSpec, Overview, Raster, Rect};
use crate::core::job::{Job, Poll};
use crate::core::layout::{self, Form, Layout};
use crate::core::view::{Axis, View};
use eframe::egui::{
    self, Align2, Color32, ColorImage, FontId, PointerButton, RichText, Sense, Stroke, TextureHandle, TextureOptions, Ui, pos2, vec2,
};
use eframe::egui_wgpu::RenderState;
use egui_plot::{HLine, Line, Plot, PlotBounds, PlotImage, PlotPoint, PlotPoints, VLine};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Level {
    None,
    Mean,
    Plane,
}

#[derive(Clone, PartialEq)]
struct Want {
    rect: Rect,
    w: usize,
    h: usize,
    agg: Agg,
    level: Level,
    generation: u64,
}

/// Hält das passende Raster zu einer Ansicht bereit: erst grob, dann in voller Auflösung.
#[derive(Default)]
struct Feed {
    want: Option<Want>,
    since: Option<Instant>,
    coarse: Option<(Want, Job<Raster>)>,
    fine: Option<Job<Option<Raster>>>,
    fine_done: bool,
    raster: Option<Arc<Raster>>,
    version: u64,
}

impl Feed {
    fn request(&mut self, ctx: &egui::Context, want: Want, o: &Arc<Overview>, v: &View, plane: [f64; 3]) {
        if self.want.as_ref() != Some(&want) {
            self.want = Some(want);
            self.since = Some(Instant::now());
            self.fine = None;
            self.fine_done = false;
            // Ein laufendes Grobbild fertig werden lassen, sonst ruckelt schnelles Zoomen.
            if self.coarse.is_none() {
                self.start_coarse(o, plane);
            }
        }
        let want = self.want.clone().unwrap();
        if let Some((job_want, j)) = &self.coarse {
            match j.poll() {
                Poll::Pending => {}
                Poll::Ready(r) => {
                    let current = *job_want == want;
                    self.publish(r);
                    self.coarse = None;
                    if !current {
                        self.start_coarse(o, plane);
                    }
                }
                Poll::Failed => self.coarse = None,
            }
        }
        if let Some(j) = &self.fine {
            match j.poll() {
                Poll::Pending => {}
                Poll::Ready(r) => {
                    if let Some(r) = r {
                        self.publish(r);
                    }
                    self.fine = None;
                    self.fine_done = true;
                }
                Poll::Failed => {
                    self.fine = None;
                    self.fine_done = true;
                }
            }
        }
        let settled = self.since.is_some_and(|t| t.elapsed() > Duration::from_millis(120));
        if self.coarse.is_none() && self.fine.is_none() && !self.fine_done && o.needs_detail(want.rect, want.w, want.h) {
            if settled {
                let (v, o) = (v.clone(), o.clone());
                self.fine = Some(Job::spawn("Details laden", move |p| {
                    let mut r = o.detail(&v, want.rect, want.w, want.h, want.agg, p)?;
                    r.subtract(plane);
                    Some(r)
                }));
            }
            ctx.request_repaint_after(Duration::from_millis(40));
        }
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(10));
        }
    }

    fn start_coarse(&mut self, o: &Arc<Overview>, plane: [f64; 3]) {
        let (o, w) = (o.clone(), self.want.clone().unwrap());
        let key = w.clone();
        let job = Job::spawn("Ansicht berechnen", move |_| {
            let mut r = o.sample(w.rect, w.w, w.h, w.agg);
            if plane != [0.0; 3] {
                r.subtract(plane);
            }
            r
        });
        self.coarse = Some((key, job));
    }

    fn publish(&mut self, r: Raster) {
        self.raster = Some(Arc::new(r));
        self.version += 1;
    }

    fn busy(&self) -> bool {
        self.coarse.is_some() || self.fine.is_some()
    }
}

pub struct Surface {
    pub spec: GridSpec,
    /// Erste und letzte Zeile (ab 0, Ende ausschließlich), wenn nicht alle Daten gemeint sind
    rows: Option<(u64, u64)>,
    range_text: String,
    range_error: Option<String>,
    use_valid: bool,
    valid: (f32, f32),
    agg: Agg,
    level: Level,
    map: Map,
    reverse: bool,
    auto_range: bool,
    range: (f32, f32),
    /// Schrittweiten in X (Spalten) und Y (Zeilen)
    pitch: [f64; 2],
    unit: String,

    /// Datei- und Einstellungsstand, für den zuletzt gerechnet wurde
    built: Option<(u64, GridSpec, Option<(u64, u64)>)>,
    layout: Option<Arc<Layout>>,
    layout_job: Option<Job<Option<Result<Layout, String>>>>,
    axis_error: Option<String>,
    overview: Option<Arc<Overview>>,
    complete: bool,
    preview_job: Option<Job<Option<Overview>>>,
    build_job: Option<Job<Option<Overview>>>,
    generation: u64,
    plane_for: Option<(u64, Level)>,
    plane: [f64; 3],
    auto: Option<(f32, f32)>,
    /// Erkannter Ersatzwert für Aussetzer und passender Gültigkeitsbereich
    dropouts: Option<(f32, (f32, f32))>,

    heat: Feed,
    tex: Option<TextureHandle>,
    tex_key: Option<(u64, Map, bool, [u32; 2])>,
    view: Rect,
    reset_view: bool,
    equal: bool,
    cursor: Option<[f64; 2]>,

    solid: Feed,
    mesh_version: u64,
    pub camera: Camera,
    region: Rect,
    quality: usize,
    height: f32,
    true_scale: bool,
    shade: bool,
    pub area: egui::Rect,
}

struct AxisView {
    origin: f64,
    step: f64,
    name: String,
    kind: Kind,
    /// Laufende Nummer statt Spaltenwert: `true` zählt Z-Spalten, `false` Zeilen
    index: Option<bool>,
}

impl AxisView {
    fn value(&self, s: f64) -> f64 {
        self.origin + s * self.step
    }

    fn unit(&self, value: f64) -> f64 {
        (value - self.origin) / self.step
    }

    fn text(&self, value: f64, res: f64) -> String {
        super::fmt_axis(value, res, self.kind, num)
    }

    /// Beschriftung der Zelle unter dem Zeiger.
    fn cell(&self, s: f64, doc: &Document, cols: usize) -> String {
        match self.index {
            Some(true) if doc.view.fmt.header_row.is_some() => doc.view.col_name(cols + s as usize),
            Some(true) => format!("Spalte {}", cols + s as usize + 1),
            Some(false) => format!("Profil {}", s as u64 + 1),
            None => format!("{} {}", self.name, self.text(self.value(s), self.step.min(1.0))),
        }
    }
}

fn num(v: f64) -> String {
    let d = if v == 0.0 { 0 } else { (4 - v.abs().log10().floor() as i32).clamp(0, 6) as usize };
    let s = format!("{v:.d$}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_owned() } else { s };
    s.replace('.', ",")
}

/// Runde Teilungswerte zwischen `a` und `b`.
fn ticks(a: f64, b: f64, n: f64, kind: Kind) -> (Vec<f64>, f64) {
    let raw = (b - a) / n;
    if !(raw > 0.0 && raw.is_finite()) {
        return (vec![], 1.0);
    }
    let p = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0].into_iter().map(|m| m * p).find(|s| *s >= raw * 0.999).unwrap_or(p * 10.0);
    let step = if kind.is_time() { super::time_step(raw * 0.7) } else { step };
    let first = (a / step).ceil() as i64;
    ((first..).map(|i| i as f64 * step).take_while(|v| *v <= b + step * 1e-6).take(30).collect(), step)
}

impl Surface {
    pub fn new(doc: &Document) -> Self {
        let empty = Rect { x0: 0.0, x1: 1.0, y0: 0.0, y1: 1.0 };
        Self {
            spec: layout::guess(&doc.view),
            rows: None,
            range_text: String::new(),
            range_error: None,
            use_valid: false,
            valid: (-1000.0, 1000.0),
            agg: Agg::Mean,
            level: Level::None,
            map: Map::Viridis,
            reverse: false,
            auto_range: true,
            range: (0.0, 1.0),
            pitch: [1.0, 1.0],
            unit: String::new(),
            built: None,
            layout: None,
            layout_job: None,
            axis_error: None,
            overview: None,
            complete: false,
            preview_job: None,
            build_job: None,
            generation: 0,
            plane_for: None,
            plane: [0.0; 3],
            auto: None,
            dropouts: None,
            heat: Feed::default(),
            tex: None,
            tex_key: None,
            view: empty,
            reset_view: true,
            equal: false,
            cursor: None,
            solid: Feed::default(),
            mesh_version: 0,
            camera: Camera::default(),
            region: empty,
            quality: 700,
            height: 0.12,
            true_scale: false,
            shade: true,
            area: egui::Rect::NOTHING,
        }
    }

    /// Die Daten im gewählten Zeilenbereich.
    fn data(&self, doc: &Document) -> View {
        let mut v = doc.view.clone();
        if let Some((a, b)) = self.rows {
            v.fmt.data_start = a;
            v.end = Some(b);
        }
        v
    }

    /// Gewählter Bereich wie in einer Tabellenkalkulation, z. B. `V22:AM500`.
    pub fn range(&self, doc: &Document) -> String {
        let (a, b) = self.rows.unwrap_or((doc.view.fmt.data_start, doc.view.n_rows()));
        let c = &self.spec.cols;
        format!("{}{}:{}{b}", letters(c.start), a + 1, letters(c.end.max(1) - 1))
    }

    /// Legt die Z-Werte fest: `A22:Z500`, oder `A:Z` für alle Zeilen.
    pub fn set_range(&mut self, doc: &Document, text: &str) -> Result<(), String> {
        let (cols, first, last) = parse_range(text).ok_or("Bitte wie A22:Z500 oder A:Z angeben.")?;
        let (start, end, n) = (doc.view.fmt.data_start, doc.view.n_rows(), doc.view.n_cols());
        if cols.end > n {
            return Err(format!("Die letzte Spalte ist {}.", letters(n.max(1) - 1)));
        }
        // Kopf und Parameterzeilen sind keine Messwerte.
        let (a, b) = (first.map_or(start, |r| (r - 1).max(start)), last.map_or(end, |r| r.min(end)));
        if a >= b {
            return Err(format!("Die Daten liegen in den Zeilen {} bis {end}.", start + 1));
        }
        let rows = (a > start || b < end).then_some((a, b));
        if rows != self.rows {
            self.rows = rows;
            // Zeilennummern bedeuten jetzt etwas anderes: von vorn beginnen.
            (self.overview, self.dropouts, self.cursor) = (None, None, None);
        }
        self.spec.cols = cols;
        self.axis_error = None;
        Ok(())
    }

    #[cfg(test)]
    pub fn is_complete(&self) -> bool {
        self.complete
    }
    #[cfg(test)]
    pub fn axis_texts(&self) -> [(String, f64, f64); 2] {
        let o = self.overview.as_ref().unwrap();
        self.axes(&o.layout).map(|a| (a.name.clone(), a.value(0.5), a.step))
    }
    #[cfg(test)]
    pub fn has_cursor(&self) -> bool {
        self.cursor.is_some()
    }
    #[cfg(test)]
    pub fn error(&self) -> Option<&str> {
        self.axis_error.as_deref()
    }
    #[cfg(test)]
    pub fn shown_max(&self) -> Option<f32> {
        self.heat.raster.as_ref()?.range().map(|r| r.1)
    }
    #[cfg(test)]
    pub fn view_rows(&self) -> (f64, f64) {
        (self.view.y0, self.view.y1)
    }

    pub fn progress(&self) -> Option<(&str, f32)> {
        let layout = self.layout_job.as_ref().map(|j| ("Achsen einlesen", j.progress.fraction()));
        layout.or_else(|| self.build_job.as_ref().map(|j| ("Alle Werte einlesen", j.progress.fraction())))
    }

    /// Baut die Übersicht auf, sobald sich Datei oder Auswahl geändert haben.
    fn update(&mut self, ctx: &egui::Context, doc: &Document, budget: usize) {
        let data = self.data(doc);
        if !doc.ready() || data.n_data_rows() == 0 {
            return;
        }
        self.spec.cols.end = self.spec.cols.end.min(doc.view.n_cols());
        self.spec.cols.start = self.spec.cols.start.min(self.spec.cols.end.saturating_sub(1));
        self.spec.valid = if self.use_valid { self.valid } else { (f32::NEG_INFINITY, f32::INFINITY) };
        // Der Punktabstand geht nur bei versetzten Profilen in das Raster selbst ein.
        let offset = self.spec.x != Axis::Row && self.spec.y != Axis::Row && self.spec.cols.len() > 1;
        self.spec.dx = if offset { self.pitch[0] } else { 1.0 };
        let key = (doc.stamp, self.spec.clone(), self.rows);
        if self.built.as_ref() != Some(&key) {
            let keep = self.built.as_ref().is_some_and(|b| b.0 == key.0 && b.2 == key.2 && b.1.same_layout(&key.1)) && self.layout.is_some();
            self.built = Some(key);
            self.complete = false;
            (self.preview_job, self.build_job) = (None, None);
            if keep {
                self.start_build(doc, budget);
            } else {
                self.layout = None;
                let (v, s) = (data, self.spec.clone());
                self.layout_job = Some(Job::spawn("Achsen einlesen", move |p| Layout::new(&v, &s, p)));
            }
        }
        match self.layout_job.as_ref().map(Job::poll) {
            Some(Poll::Ready(l)) => {
                self.layout_job = None;
                match l {
                    Some(Ok(l)) => {
                        self.layout = Some(Arc::new(l));
                        self.start_build(doc, budget);
                    }
                    Some(Err(e)) => {
                        self.axis_error = Some(e);
                        // Zurück zur letzten brauchbaren Auswahl
                        let bad = (self.spec.x, self.spec.y);
                        let good = self.overview.as_ref().map(|o| (o.spec.x, o.spec.y)).filter(|g| *g != bad);
                        (self.spec.x, self.spec.y) = good.unwrap_or((Axis::Row, Axis::Row));
                        ctx.request_repaint();
                    }
                    None => {}
                }
            }
            Some(Poll::Failed) => self.layout_job = None,
            Some(Poll::Pending) => ctx.request_repaint_after(Duration::from_millis(20)),
            None => {}
        }
        match self.preview_job.as_ref().map(Job::poll) {
            Some(Poll::Ready(o)) => {
                self.preview_job = None;
                if let (Some(o), false) = (o, self.complete) {
                    self.adopt(o);
                }
            }
            Some(Poll::Failed) => self.preview_job = None,
            _ => {}
        }
        match self.build_job.as_ref().map(Job::poll) {
            Some(Poll::Ready(o)) => {
                self.build_job = None;
                if let Some(o) = o {
                    self.adopt(o);
                    self.complete = true;
                }
            }
            Some(Poll::Failed) => self.build_job = None,
            Some(Poll::Pending) => ctx.request_repaint_after(Duration::from_millis(50)),
            None => {}
        }
        if let Some(o) = &self.overview {
            if self.plane_for != Some((self.generation, self.level)) {
                self.plane_for = Some((self.generation, self.level));
                let mut r = o.sample(o.full(), 600, 600, Agg::Mean);
                self.plane = match self.level {
                    Level::None => [0.0; 3],
                    Level::Plane => r.plane(),
                    Level::Mean => {
                        let ok = || r.vals.iter().filter(|v| v.is_finite());
                        [ok().map(|v| *v as f64).sum::<f64>() / ok().count().max(1) as f64, 0.0, 0.0]
                    }
                };
                r.subtract(self.plane);
                self.auto = r.quantiles(0.002);
            }
        }
    }

    fn start_build(&mut self, doc: &Document, budget: usize) {
        let Some(l) = self.layout.clone() else { return };
        let (v, s, k) = (self.data(doc), self.spec.clone(), l.clone());
        self.preview_job = Some(Job::spawn("Vorschau", move |_| grid::preview(&v, &s, &k, 1024)));
        let (v, s) = (self.data(doc), self.spec.clone());
        self.build_job = Some(Job::spawn("Alle Werte einlesen", move |p| grid::build(&v, &s, &l, budget, p)));
    }

    /// Übernimmt eine neue Übersicht; bei geänderter Einteilung beginnt die Ansicht von vorn.
    fn adopt(&mut self, o: Overview) {
        let full = o.full();
        let fresh = self.overview.as_ref().is_none_or(|old| {
            let moved = (old.layout.origin, old.layout.step) != (o.layout.origin, o.layout.step);
            !old.spec.same_layout(&o.spec) || moved || self.region.x1 > full.x1 || self.region.y1 > full.y1
        });
        if fresh {
            self.region = full;
            self.view = full;
            self.reset_view = true;
            self.cursor = None;
        }
        // Nur die rohe Übersicht verrät Ersatzwerte.
        if o.spec.valid == (f32::NEG_INFINITY, f32::INFINITY) && (fresh || self.dropouts.is_none()) {
            self.dropouts = grid::find_dropouts(&o.mean);
        }
        self.overview = Some(Arc::new(o));
        self.generation += 1;
    }

    /// Nullpunkt, Schrittweite, Name und Typ der beiden Anzeigeachsen.
    fn axes(&self, l: &Layout) -> [AxisView; 2] {
        std::array::from_fn(|k| {
            if let Some((name, kind)) = &l.names[k] {
                return AxisView { origin: l.origin[k], step: l.step[k], name: name.clone(), kind: *kind, index: None };
            }
            // Gedreht tauschen Spalten- und Zeilennummer die Plätze.
            let column = (k == 0) != l.flipped();
            let step = self.pitch[if column { 0 } else { 1 }];
            let word = if column { "Spalte" } else { "Profil" };
            let name = match (self.unit.is_empty(), step == 1.0) {
                (true, true) => word.to_owned(),
                (true, false) => format!("{word} × Abstand"),
                _ => format!("{} [{}]", ["X", "Y"][k], self.unit),
            };
            AxisView { origin: 0.0, step, name, kind: Kind::Number, index: Some(column) }
        })
    }

    fn limits(&self) -> (f32, f32) {
        let (a, b) = if self.auto_range { self.auto.unwrap_or((0.0, 1.0)) } else { self.range };
        let (a, b) = if self.map == Map::Diverging && self.auto_range {
            let m = a.abs().max(b.abs());
            (-m, m)
        } else {
            (a, b)
        };
        if b > a { (a, b) } else { (a - 0.5, a + 0.5) }
    }

    fn lut(&self) -> [Color32; 256] {
        let mut l = self.map.lut();
        if self.reverse {
            l.reverse();
        }
        l
    }

    fn want(&self, rect: Rect, w: usize, h: usize) -> Want {
        Want { rect, w, h, agg: self.agg, level: self.level, generation: self.generation }
    }

    // ---- Einstellungen ---------------------------------------------------------------

    pub fn side_panel(&mut self, ui: &mut Ui, doc: &Document, three_d: bool, marked: (Range<u64>, Range<usize>)) {
        ui.heading(if three_d { "3D-Ansicht" } else { "Heatmap" });
        egui::ScrollArea::vertical().show(ui, |ui| {
            let grid = |id: &str| egui::Grid::new(id.to_owned()).num_columns(3).spacing([6.0, 5.0]);
            super::section(ui, "z", "Z-Werte", true, |ui| {
                let id = ui.make_persistent_id("bereich");
                if !ui.memory(|m| m.has_focus(id)) && self.range_error.is_none() {
                    self.range_text = self.range(doc);
                }
                let mut go = None;
                ui.horizontal(|ui| {
                    ui.label("Bereich");
                    let t = egui::TextEdit::singleline(&mut self.range_text).id(id).desired_width(140.0).hint_text("A22:Z500");
                    let r = ui.add(t).on_hover_text(
                        "Erste und letzte Zelle der Messwerte wie in Excel, z. B. A22:Z500. Nur Spalten gehen auch: A:Z. Enter übernimmt.",
                    );
                    if r.lost_focus() {
                        go = Some(self.range_text.clone());
                    }
                });
                let (mr, mc) = marked;
                ui.horizontal_wrapped(|ui| {
                    let hint = "Markiere die Werte in der Tabelle und übernimm sie hier als Bereich.";
                    let b = ui.add_enabled(mc.len() > 1 || mr.end - mr.start > 1, egui::Button::new("Markierung übernehmen"));
                    if b.on_hover_text(hint).on_disabled_hover_text(hint).clicked() {
                        go = Some(range_text(&mr, &mc));
                    }
                    if ui.button("Erkennen").on_hover_text("Bereich und Achsen wieder automatisch bestimmen").clicked() {
                        let s = layout::guess(&doc.view);
                        go = Some(range_text(&(0..1), &s.cols));
                        (self.spec.x, self.spec.y) = (s.x, s.y);
                    }
                });
                if let Some(t) = go {
                    self.range_error = self.set_range(doc, &t).err();
                }
                if let Some(e) = &self.range_error {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                if doc.view.fmt.header_row.is_some() {
                    let c = &self.spec.cols;
                    let (a, b) = (doc.view.col_name(c.start), doc.view.col_name(c.end.max(1) - 1));
                    let t = if c.len() == 1 { a } else { format!("{a}\nbis {b}\n({} Spalten)", c.len()) };
                    ui.label(RichText::new(t).weak());
                }
            });
            let many = self.spec.cols.len() > 1;
            let (x_own, y_own) = (self.spec.x != Axis::Row, self.spec.y != Axis::Row);
            super::section(ui, "achsen", "Achsen und Abstände", true, |ui| {
                let place = "Nummer der Z-Spalte";
                let mut changed = false;
                for (k, name, row) in [(0, "X-Achse", place), (1, "Y-Achse", if x_own && !y_own { place } else { "Zeilennummer" })] {
                    ui.horizontal(|ui| {
                        ui.label(name);
                        ui.vertical(|ui| {
                            let a = if k == 0 { &mut self.spec.x } else { &mut self.spec.y };
                            changed |= super::axis_picker(ui, name, &doc.view, a, row);
                        });
                    });
                }
                if changed {
                    self.axis_error = None;
                }
                if let Some(e) = &self.axis_error {
                    ui.colored_label(ui.visuals().warn_fg_color, e);
                }
                let hint = match (x_own, y_own) {
                    (true, true) if many => "Jede Zeile beginnt am Punkt (X, Y), weitere Z-Spalten folgen in X.",
                    (true, true) => "Jede Zeile ist ein Messpunkt (X, Y, Z).",
                    (true, false) => "Gedreht: Jede Zeile steht senkrecht über ihrem X-Wert.",
                    _ => "",
                };
                if !hint.is_empty() {
                    ui.label(RichText::new(hint).weak());
                }
                if matches!(self.layout.as_ref().map(|l| &l.form), Some(Form::Cloud(c)) if c.scattered) {
                    ui.label(RichText::new("Kleine Lücken zwischen den Messpunkten sind aus den Nachbarn gefüllt.").weak());
                }
                grid("abstand").show(ui, |ui| {
                    if !(x_own && y_own) || many {
                        ui.label("Abstand Z-Spalten").on_hover_text("Abstand zweier Z-Spalten, z. B. Punktabstand des Scanners in mm");
                        ui.add(super::num(&mut self.pitch[0]).speed(0.001).range(1e-9..=1e9).max_decimals(9).update_while_editing(false));
                        ui.end_row();
                    }
                    if !x_own && !y_own {
                        ui.label("Abstand Zeilen").on_hover_text("Abstand zweier Zeilen, z. B. Vorschub je Profil in mm");
                        ui.add(super::num(&mut self.pitch[1]).speed(0.001).range(1e-9..=1e9).max_decimals(9));
                        ui.end_row();
                    }
                    if !(x_own && y_own) {
                        ui.label("Einheit");
                        ui.add(egui::TextEdit::singleline(&mut self.unit).desired_width(60.0).hint_text("mm"));
                        ui.end_row();
                    }
                });
            });
            let title = if self.dropouts.is_some() && !self.use_valid { "⚠ Aussetzer" } else { "Aussetzer" };
            super::section(ui, "aussetzer", title, false, |ui| {
                ui.checkbox(&mut self.use_valid, "Nur gültige Werte").on_hover_text("Blendet Aussetzer des Sensors aus, z. B. −999 oder 0");
                if let (Some((code, valid)), false) = (self.dropouts, self.use_valid) {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("Der Wert {} kommt mehrfach vor und sieht nach Aussetzern aus.", num(code as f64)),
                    );
                    if ui.button("Aussetzer ausblenden").clicked() {
                        self.hide_dropouts(valid);
                    }
                }
                if self.use_valid {
                    ui.horizontal(|ui| {
                        ui.label("von");
                        ui.add(super::num(&mut self.valid.0).speed(0.1).update_while_editing(false));
                        ui.label("bis");
                        ui.add(super::num(&mut self.valid.1).speed(0.1).update_while_editing(false));
                    });
                }
            });

            super::section(ui, "auswertung", "Auswertung", false, |ui| {
                ui.label("Zusammengefasste Werte zeigen");
                ui.horizontal(|ui| {
                    for (a, n) in [(Agg::Mean, "Mittel"), (Agg::Min, "Minimum"), (Agg::Max, "Maximum")] {
                        ui.selectable_value(&mut self.agg, a, n)
                            .on_hover_text("Gilt, wenn mehrere Messwerte auf einen Bildpunkt fallen. Min/Max machen einzelne Spitzen sichtbar.");
                    }
                });
                ui.label("Nullabgleich");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.level, Level::None, "Aus");
                    ui.selectable_value(&mut self.level, Level::Mean, "Mittelwert");
                    ui.selectable_value(&mut self.level, Level::Plane, "Ebene").on_hover_text("Entfernt Schieflage durch eine Ausgleichsebene");
                });
            });
            super::section(ui, "farben", "Farben", true, |ui| {
                egui::ComboBox::from_label("Farbskala").selected_text(self.map.name()).show_ui(ui, |ui| {
                    for (m, n) in Map::ALL {
                        ui.selectable_value(&mut self.map, m, n);
                    }
                });
                ui.checkbox(&mut self.reverse, "Farben umkehren");
                let lim = self.limits();
                if ui.checkbox(&mut self.auto_range, "Farbbereich automatisch").changed() && !self.auto_range {
                    self.range = lim;
                }
                if !self.auto_range {
                    let speed = ((lim.1 - lim.0) / 300.0).max(1e-6);
                    ui.horizontal(|ui| {
                        ui.add(super::num(&mut self.range.0).speed(speed));
                        ui.label("bis");
                        ui.add(super::num(&mut self.range.1).speed(speed));
                    });
                }
                let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width().min(230.0), 12.0), Sense::hover());
                let lut = self.lut();
                for i in 0..64 {
                    let x = bar.min.x + bar.width() * i as f32 / 64.0;
                    let r = egui::Rect::from_min_size(pos2(x, bar.min.y), vec2(bar.width() / 64.0 + 0.5, bar.height()));
                    ui.painter().rect_filled(r, 0.0, lut[i * 255 / 63]);
                }
                ui.horizontal(|ui| {
                    ui.set_width(bar.width());
                    ui.label(num(lim.0 as f64));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(num(lim.1 as f64)));
                });
            });

            if three_d {
                super::section(ui, "ausschnitt", "Ausschnitt", false, |ui| {
                    let full = self.overview.as_ref().map_or(self.region, |o| o.full());
                    let axes = self.overview.as_ref().map(|o| self.axes(&o.layout));
                    let r = &mut self.region;
                    grid("ausschnitt").show(ui, |ui| {
                        let parts = [(&mut r.x0, &mut r.x1, full.x1), (&mut r.y0, &mut r.y1, full.y1)];
                        for (k, (a, b, max)) in parts.into_iter().enumerate() {
                            let Some(ax) = axes.as_ref().map(|a| &a[k]) else { continue };
                            ui.label(["X", "Y"][k]).on_hover_text(&ax.name);
                            // Nummern zählen in ganzen Schritten, Spaltenwerte in ihrer eigenen Einheit.
                            let own = ax.index.is_none();
                            let show = |u: f64| if own { ax.value(u) } else { u };
                            let min = (max * 0.001).max(if own { 1e-6 } else { 2.0 }).min(max);
                            let speed = (show(max) - show(0.0)) / 1000.0;
                            let (a_max, b_min) = ((*b - min).max(0.0), (*a + min).min(max));
                            for (lo, v, hi) in [(0.0, &mut *a, a_max), (b_min, &mut *b, max)] {
                                let mut t = show(*v);
                                let mut d = super::num(&mut t).range(show(lo)..=show(hi)).speed(speed).max_decimals(if own { 4 } else { 0 });
                                if ax.kind.is_time() {
                                    d = d.custom_formatter(move |v, _| super::fmt_time(v, 1.0)).custom_parser(move |t| {
                                        let t = crate::core::parse::parse_time(t.as_bytes())?;
                                        // Nur eine Uhrzeit getippt: Tag des Anfangs beibehalten
                                        Some(if t < 86400.0 { (show(0.0) / 86400.0).floor() * 86400.0 + t } else { t })
                                    });
                                }
                                if ui.add(d).changed() {
                                    *v = if own { ax.unit(t) } else { t }.clamp(lo, hi.max(lo));
                                }
                            }
                            ui.end_row();
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Alles").clicked() {
                            self.region = full;
                        }
                        if ui.button("Wie Heatmap").on_hover_text("Übernimmt den in der Heatmap gezoomten Bereich").clicked() {
                            let v = self.view;
                            let r = Rect {
                                x0: v.x0.max(0.0).floor(),
                                x1: v.x1.min(full.x1).ceil(),
                                y0: v.y0.max(0.0).floor(),
                                y1: v.y1.min(full.y1).ceil(),
                            };
                            if r.x1 - r.x0 >= 2.0 && r.y1 - r.y0 >= 2.0 {
                                self.region = r;
                            }
                        }
                    });
                });
                super::section(ui, "ansicht3d", "Ansicht", true, |ui| {
                    ui.add_enabled(
                        !self.true_scale,
                        egui::Slider::new(&mut self.height, 0.02..=1.5)
                            .custom_parser(super::parse_num)
                            .custom_formatter(super::fmt_num)
                            .text("Überhöhung"),
                    );
                    ui.checkbox(&mut self.true_scale, "Maßstäblich")
                        .on_hover_text("X, Y und Z im selben Maßstab. Dafür müssen Abstand X und Y in der Einheit der Z-Werte angegeben sein.");
                    ui.checkbox(&mut self.shade, "Schattierung");
                    ui.horizontal(|ui| {
                        ui.label("Netz");
                        for (q, n) in [(400, "schnell"), (700, "mittel"), (1400, "fein")] {
                            ui.selectable_value(&mut self.quality, q, n);
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        let d = Camera::default();
                        for (n, yaw, pitch) in [("Schräg", d.yaw, d.pitch), ("Oben", 0.0, 1.57), ("Vorne", 0.0, 0.0), ("Seite", 1.5708, 0.0)] {
                            if ui.button(n).clicked() {
                                self.camera = Camera { yaw, pitch, ..d };
                            }
                        }
                    });
                    ui.label(RichText::new("Links ziehen: drehen. Mittlere oder rechte Taste: verschieben. Mausrad: zoomen.").weak());
                });
            } else {
                ui.checkbox(&mut self.equal, "X und Y gleicher Maßstab");
                if ui.button("Alles zeigen").clicked() {
                    self.reset_view = true;
                }
                ui.label(
                    RichText::new(
                        "Links oder mit der mittleren Taste ziehen: verschieben. Mausrad: zoomen. Klick: Profil- und Längsschnitt an dieser Stelle.",
                    )
                    .weak(),
                );
            }
            if let (true, Some(o)) = (self.complete, &self.overview) {
                if o.fy > 1.0 && !matches!(o.layout.form, Form::Cloud(_)) {
                    let t = format!("Übersicht fasst je {} Profile zusammen. Beim Hineinzoomen werden die Originalwerte nachgeladen.", o.fy);
                    ui.label(RichText::new(t).weak());
                }
            }
        });
    }

    // ---- Heatmap ---------------------------------------------------------------------

    pub fn heatmap(&mut self, ui: &mut Ui, doc: &Document, budget: usize) {
        self.area = ui.available_rect_before_wrap();
        self.update(ui.ctx(), doc, budget);
        let Some(o) = self.overview.clone() else {
            waiting(ui, doc);
            return;
        };
        if self.cursor.is_some() {
            egui::Panel::bottom("schnitte").resizable(true).default_size(210.0).min_size(120.0).show(ui, |ui| self.sections(ui, doc, &o));
        }
        let full = o.full();
        let [ax, ay] = self.axes(&o.layout);
        let (kx, ky) = (ax.kind, ay.kind);
        let mut plot = Plot::new(("heatmap", doc.id))
            .x_axis_label(ax.name.clone())
            .y_axis_label(ay.name.clone())
            .x_axis_formatter(move |m, _| super::fmt_axis(m.value, m.step_size, kx, num))
            .y_axis_formatter(move |m, _| super::fmt_axis(m.value, m.step_size, ky, num))
            .y_axis_min_width(56.0)
            .show_grid(false);
        if kx.is_time() {
            plot = plot.x_grid_spacer(egui_plot::uniform_grid_spacer(super::time_grid));
        }
        if ky.is_time() {
            plot = plot.y_grid_spacer(egui_plot::uniform_grid_spacer(super::time_grid));
        }
        if self.equal {
            plot = plot.data_aspect(1.0);
        }
        let reset = std::mem::take(&mut self.reset_view);
        let shown = self.heat.raster.clone();
        self.upload(ui.ctx());
        let tex = self.tex.as_ref().map(|t| t.id());
        let cursor = self.cursor;
        let ink = ui.visuals().strong_text_color();
        let out = plot.show(ui, |p| {
            super::middle_pan(p);
            if reset {
                p.set_plot_bounds(PlotBounds::from_min_max([ax.value(0.0), ay.value(0.0)], [ax.value(full.x1), ay.value(full.y1)]));
            }
            if let (Some(r), Some(t)) = (&shown, tex) {
                let c = PlotPoint::new(ax.value((r.rect.x0 + r.rect.x1) / 2.0), ay.value((r.rect.y0 + r.rect.y1) / 2.0));
                let size = [((r.rect.x1 - r.rect.x0) * ax.step) as f32, ((r.rect.y1 - r.rect.y0) * ay.step) as f32];
                p.image(PlotImage::new("", t, c, size).allow_hover(false));
            }
            if let Some(c) = cursor {
                p.vline(VLine::new("", ax.value(c[0].floor() + 0.5)).color(ink).width(1.0).allow_hover(false));
                p.hline(HLine::new("", ay.value(c[1].floor() + 0.5)).color(ink).width(1.0).allow_hover(false));
            }
        });
        if out.response.double_clicked() {
            self.reset_view = true;
        }
        let t = out.transform;
        let (b, frame) = (*t.bounds(), *t.frame());
        let (lo, hi) = (b.min(), b.max());
        let view = Rect { x0: ax.unit(lo[0]), x1: ax.unit(hi[0]), y0: ay.unit(lo[1]), y1: ay.unit(hi[1]) };
        if view.x1 > view.x0 && view.y1 > view.y0 {
            self.view = view;
            let scale = ui.ctx().pixels_per_point();
            let (w, h) = ((frame.width() * scale) as usize, (frame.height() * scale) as usize);
            // Nur den Teil anfordern, der Daten enthält.
            let r = Rect { x0: view.x0.max(0.0), x1: view.x1.min(full.x1), y0: view.y0.max(0.0), y1: view.y1.min(full.y1) };
            if r.x1 > r.x0 && r.y1 > r.y0 {
                let part = |a: f64, b: f64, n: usize| ((a / b * n as f64).ceil() as usize).clamp(1, 4096);
                let want = self.want(r, part(r.x1 - r.x0, view.x1 - view.x0, w), part(r.y1 - r.y0, view.y1 - view.y0, h));
                let data = self.data(doc);
                self.heat.request(ui.ctx(), want, &o, &data, self.plane);
            }
        }
        let pointer = out.response.hover_pos().map(|p| t.value_from_position(p));
        if let Some(v) = pointer {
            let (x, y) = (ax.unit(v.x), ay.unit(v.y));
            if x >= 0.0 && y >= 0.0 && x < full.x1 && y < full.y1 {
                if out.response.clicked() {
                    self.cursor = Some([x, y]);
                }
                let z = shown.as_ref().and_then(|r| lookup(r, x, y));
                let z = z.map_or("ungültig".to_owned(), |z| num(z as f64));
                let s = {
                    let c = o.spec.cols.start;
                    format!("{}   {}   Z {z}", ax.cell(x, doc, c), ay.cell(y, doc, c))
                };
                let pos = frame.left_top() + vec2(10.0, 10.0);
                let g = ui.painter().layout_no_wrap(s, FontId::proportional(13.0), ui.visuals().text_color());
                ui.painter().rect_filled(egui::Rect::from_min_size(pos, g.size()).expand(5.0), 4.0, ui.visuals().panel_fill.gamma_multiply(0.9));
                ui.painter().galley(pos, g, Color32::WHITE);
            }
        }
        if !self.complete {
            ui.painter().text(
                frame.right_top() + vec2(-8.0, 8.0),
                Align2::RIGHT_TOP,
                "Vorschau aus Stichproben",
                FontId::proportional(12.0),
                ui.visuals().warn_fg_color,
            );
        }
    }

    fn upload(&mut self, ctx: &egui::Context) {
        let Some(r) = &self.heat.raster else { return };
        let (a, b) = self.limits();
        let key = (self.heat.version, self.map, self.reverse, [a.to_bits(), b.to_bits()]);
        if self.tex_key == Some(key) {
            return;
        }
        let lut = self.lut();
        let mut img = ColorImage::filled([r.w, r.h], Color32::TRANSPARENT);
        let k = 255.0 / (b - a);
        for (j, row) in r.vals.chunks(r.w).enumerate() {
            let out = &mut img.pixels_mut()[(r.h - 1 - j) * r.w..][..r.w];
            for (o, v) in out.iter_mut().zip(row) {
                if v.is_finite() {
                    *o = lut[((v - a) * k).clamp(0.0, 255.0) as usize];
                }
            }
        }
        match &mut self.tex {
            Some(t) => t.set(img, TextureOptions::NEAREST),
            None => self.tex = Some(ctx.load_texture("heatmap", img, TextureOptions::NEAREST)),
        }
        self.tex_key = Some(key);
    }

    /// Profil- und Längsschnitt an der angeklickten Stelle.
    fn sections(&mut self, ui: &mut Ui, doc: &Document, o: &Overview) {
        let Some([x, y]) = self.cursor else { return };
        let (col, row) = (x.floor(), y.floor());
        let axes = self.axes(&o.layout);
        let key = egui::Id::unique(("schnitte", doc.id));
        type Cut = Arc<(Vec<[f64; 2]>, Vec<[f64; 2]>)>;
        let state = (col as u64, row as u64, self.generation, self.level as u8, self.agg as u8);
        let cached: Option<((u64, u64, u64, u8, u8), Cut)> = ui.data(|d| d.get_temp(key));
        let cut = match cached {
            Some((s, c)) if s == state => c,
            _ => {
                let (across, along) = self.cuts(doc, o, x, y);
                let c: Cut = Arc::new((across, along));
                ui.data_mut(|d| d.insert_temp(key, (state, c.clone())));
                c
            }
        };
        ui.horizontal(|ui| {
            let c = o.spec.cols.start;
            ui.label(format!("Schnitte bei {} und {}", axes[0].cell(x, doc, c), axes[1].cell(y, doc, c)));
            if ui.small_button("✕").on_hover_text("Schnitte schließen").clicked() {
                self.cursor = None;
            }
        });
        let (w, h) = ((ui.available_width() - 8.0) / 2.0, ui.available_height());
        let dark = ui.visuals().dark_mode;
        ui.horizontal(|ui| {
            for (k, (pts, name)) in [(&cut.0, &axes[0].name), (&cut.1, &axes[1].name)].into_iter().enumerate() {
                let kind = axes[k].kind;
                Plot::new(("schnitt", k))
                    .width(w)
                    .height(h)
                    .x_axis_label(name.clone())
                    .grid_color(super::chart::grid_color(dark))
                    .x_axis_formatter(move |m, _| super::fmt_axis(m.value, m.step_size, kind, num))
                    .y_axis_formatter(|m, _| num(m.value))
                    .label_formatter(move |p| match p {
                        egui_plot::HoverPosition::NearDataPoint { position, .. } => {
                            Some(format!("{}\nZ: {}", super::fmt_axis(position.x, 0.001, kind, num), num(position.y)))
                        }
                        _ => None,
                    })
                    .show(ui, |p| p.line(Line::new("", PlotPoints::new(pts.clone())).color(super::colors::series(0, dark)).width(1.6)));
            }
        });
    }

    /// Werte entlang X (bei festem Y) und entlang Y (bei festem X).
    fn cuts(&self, doc: &Document, o: &Overview, x: f64, y: f64) -> (Vec<[f64; 2]>, Vec<[f64; 2]>) {
        let axes = self.axes(&o.layout);
        let (full, p, l) = (o.full(), self.plane, &o.layout);
        // Aus der Übersicht, für die Richtung über viele Zeilen
        let sampled = |k: usize| -> Vec<[f64; 2]> {
            let (len, n) = (l.size[k], (l.size[k] as usize).clamp(1, 3000));
            let (rect, w, h) = if k == 0 {
                (Rect { y0: y.floor(), y1: y.floor() + 1.0, ..full }, n, 1)
            } else {
                (Rect { x0: x.floor(), x1: x.floor() + 1.0, ..full }, 1, n)
            };
            let mut t = o.sample(rect, w, h, self.agg);
            t.subtract(p);
            let at = |i: usize| axes[k].value((i as f64 + 0.5) / n as f64 * len);
            t.vals.iter().enumerate().filter(|(_, v)| v.is_finite()).map(|(i, v)| [at(i), *v as f64]).collect()
        };
        // Ein einzelnes Profil kommt unverdichtet aus der Datei.
        let profile = |at: f64| -> Option<Vec<[f64; 2]>> {
            let data = self.data(doc);
            let r = data.fmt.data_start + l.file_row(at)?;
            let mut z = vec![f32::NAN; o.spec.cols.len()];
            data.for_rows(r..r + 1, |r, src, line| data.row_f32(r, src, line, o.spec.cols.clone(), &mut z));
            let k = if l.flipped() { 1 } else { 0 };
            let ok = |v: f32| v >= o.spec.valid.0 && v <= o.spec.valid.1;
            let point = |i: usize, v: f32| {
                let i = i as f64 + 0.5;
                let (px, py) = if k == 0 { (i, y.floor() + 0.5) } else { (x.floor() + 0.5, i) };
                [axes[k].value(i), v as f64 - p[0] - p[1] * px - p[2] * py]
            };
            Some(z.iter().enumerate().filter(|(_, v)| ok(**v)).map(|(i, v)| point(i, *v)).collect())
        };
        if l.flipped() { (sampled(0), profile(x).unwrap_or_else(|| sampled(1))) } else { (profile(y).unwrap_or_else(|| sampled(0)), sampled(1)) }
    }

    fn hide_dropouts(&mut self, valid: (f32, f32)) {
        self.valid = (valid.0.max(-1e9), valid.1.min(1e9));
        self.use_valid = true;
    }

    /// Für automatische Aufnahmen: Aussetzer ausblenden, sobald sie erkannt sind.
    pub fn demo(&mut self) {
        if let (Some((_, valid)), false) = (self.dropouts, self.use_valid) {
            self.hide_dropouts(valid);
        }
    }

    // ---- 3D --------------------------------------------------------------------------

    pub fn solid(&mut self, ui: &mut Ui, doc: &Document, rs: &RenderState, gpu: &mut Option<(u64, Renderer)>, budget: usize) {
        self.area = ui.available_rect_before_wrap();
        self.update(ui.ctx(), doc, budget);
        let Some(o) = self.overview.clone() else {
            waiting(ui, doc);
            return;
        };
        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        if gpu.as_ref().is_none_or(|g| g.0 != doc.id) {
            let r = gpu.take().map_or_else(|| Renderer::new(rs), |g| g.1);
            *gpu = Some((doc.id, r));
            self.mesh_version = 0;
        }
        let renderer = &mut gpu.as_mut().unwrap().1;

        let side = self.quality.min(renderer.max_side());
        let r = self.region;
        let fit = |span: f64| (span as usize).clamp(2, side);
        let want = self.want(r, fit(r.x1 - r.x0), fit(r.y1 - r.y0));
        let data = self.data(doc);
        self.solid.request(ui.ctx(), want, &o, &data, self.plane);
        if self.solid.version != self.mesh_version {
            if let Some(r) = &self.solid.raster {
                renderer.set_data(r);
                self.mesh_version = self.solid.version;
            }
        }
        let Some(shown) = self.solid.raster.as_ref().map(|r| r.rect) else { return };

        // Kamera
        let c = &mut self.camera;
        let d = resp.drag_delta();
        if resp.dragged_by(PointerButton::Primary) && !ui.input(|i| i.modifiers.shift) {
            c.yaw -= d.x * 0.008;
            c.pitch = (c.pitch + d.y * 0.008).clamp(-1.57, 1.57);
        } else if resp.dragged() {
            let [right, up, _] = c.axes();
            let k = c.dist * 0.73 / rect.height();
            c.target = c.target + right * (-d.x * k) + up * (d.y * k);
        }
        if resp.hovered() {
            let (s, z) = ui.input(|i| (i.smooth_scroll_delta().y, i.zoom_delta()));
            c.dist = (c.dist * (-s * 0.002).exp() / z).clamp(0.05, 20.0);
        }
        if resp.double_clicked() {
            *c = Camera::default();
        }

        // Längere Seite = 2 Einheiten; sehr lange Scans werden auf 1:2 gestaucht.
        let lim = self.limits();
        let [ax, ay] = self.axes(&o.layout);
        let (lx, ly) = ((shown.x1 - shown.x0) * ax.step, (shown.y1 - shown.y0) * ay.step);
        let unit = 2.0 / lx.max(ly);
        let squeeze = |v: f64| if self.true_scale { (v * unit) as f32 } else { (v * unit).max(1.0) as f32 };
        let sz = if self.true_scale { ((lim.1 - lim.0) as f64 * unit) as f32 } else { self.height * 2.0 };
        let size = [squeeze(lx), squeeze(ly), sz.max(1e-5)];
        let cam = self.camera;
        let m = cam.matrix(rect.width() / rect.height().max(1.0));
        let scale = ui.ctx().pixels_per_point();
        let px = [(rect.width() * scale) as u32, (rect.height() * scale) as u32];
        let look = Look { size, range: lim, shade: if self.shade { 1.0 } else { 0.0 } };
        let id = renderer.render(px, m, &cam, look, &self.lut());

        // Achsen liegen hinter der Fläche, Beschriftung davor.
        let painter = ui.painter_at(rect);
        let at = |x: f32, y: f32, z: f32| {
            let p = project(&m, Vec3::new(x * size[0] / 2.0, y * size[1] / 2.0, z * size[2] / 2.0))?;
            Some(pos2(rect.center().x + p[0] * rect.width() / 2.0, rect.center().y - p[1] * rect.height() / 2.0))
        };
        let line = Stroke::new(1.0, ui.visuals().weak_text_color().gamma_multiply(0.6));
        let seg = |a: Option<egui::Pos2>, b: Option<egui::Pos2>| {
            if let (Some(a), Some(b)) = (a, b) {
                painter.line_segment([a, b], line);
            }
        };
        let floor = if cam.pitch >= 0.0 { -1.0 } else { 1.0 };
        for (a, b) in [((-1.0, -1.0), (1.0, -1.0)), ((1.0, -1.0), (1.0, 1.0)), ((1.0, 1.0), (-1.0, 1.0)), ((-1.0, 1.0), (-1.0, -1.0))] {
            seg(at(a.0, a.1, floor), at(b.0, b.1, floor));
        }
        let b = cam.axes()[2];
        // Vordere Kanten tragen X und Y, die äußerste linke Ecke trägt Z.
        let (fx, fy) = (if b.x >= 0.0 { 1.0 } else { -1.0 }, if b.y >= 0.0 { 1.0 } else { -1.0 });
        let corner = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
            .into_iter()
            .filter_map(|(x, y)| at(x, y, 0.0).map(|p| (p.x, x, y)))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, x, y)) = corner {
            seg(at(x, y, -1.0), at(x, y, 1.0));
        }
        if let Some(id) = id {
            painter.image(id, rect, egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        let font = FontId::proportional(12.0);
        let ink = ui.visuals().text_color();
        let mid = at(0.0, 0.0, floor).unwrap_or(rect.center());
        let label = |p: Option<egui::Pos2>, out: f32, s: String, strong: bool| {
            let Some(p) = p else { return };
            let dir = (p - mid).normalized() * out;
            painter.text(p + dir, Align2::CENTER_CENTER, s, font.clone(), if strong { ink } else { ink.gamma_multiply(0.75) });
        };
        let flat = cam.pitch.abs() < 0.08;
        if !(flat && b.x.abs() > 0.95) {
            let (a, e) = (ax.value(shown.x0), ax.value(shown.x1));
            let (marks, res) = ticks(a, e, 5.0, ax.kind);
            for v in marks {
                let x = ((v - a) / (e - a) * 2.0 - 1.0) as f32;
                seg(at(x, fy, floor), at(x, fy * 1.02, floor));
                label(at(x, fy, floor), if ax.kind.is_time() { 48.0 } else { 18.0 }, ax.text(v, res), false);
            }
            label(at(0.0, fy, floor), if ax.kind.is_time() { 100.0 } else { 52.0 }, ax.name.clone(), true);
        }
        if !(flat && b.y.abs() > 0.95) {
            let (a, e) = (ay.value(shown.y0), ay.value(shown.y1));
            let (marks, res) = ticks(a, e, 5.0, ay.kind);
            for v in marks {
                let y = ((v - a) / (e - a) * 2.0 - 1.0) as f32;
                label(at(fx, y, floor), if ay.kind.is_time() { 48.0 } else { 30.0 }, ay.text(v, res), false);
            }
            label(at(fx, 0.0, floor), if ay.kind.is_time() { 100.0 } else { 66.0 }, ay.name.clone(), true);
        }
        if let Some((_, x, y)) = corner.filter(|_| cam.pitch.abs() < 1.4) {
            for v in ticks(lim.0 as f64, lim.1 as f64, 4.0, Kind::Number).0 {
                let z = ((v - lim.0 as f64) / (lim.1 - lim.0) as f64 * 2.0 - 1.0) as f32;
                if let Some(p) = at(x, y, z) {
                    painter.text(p - vec2(6.0, 0.0), Align2::RIGHT_CENTER, num(v), font.clone(), ink.gamma_multiply(0.75));
                }
            }
            if let Some(p) = at(x, y, 1.0) {
                painter.text(p - vec2(6.0, 16.0), Align2::RIGHT_CENTER, "Z", font.clone(), ink);
            }
        }
        if !self.complete {
            painter.text(rect.right_top() + vec2(-8.0, 8.0), Align2::RIGHT_TOP, "Vorschau aus Stichproben", font, ui.visuals().warn_fg_color);
        }
    }
}

/// Markierung als Bereichsangabe; eine einzelne Zeile legt nur die Spalten fest.
pub fn range_text(rows: &Range<u64>, cols: &Range<usize>) -> String {
    let (a, z) = (letters(cols.start), letters(cols.end.max(1) - 1));
    if rows.end - rows.start > 1 { format!("{a}{}:{z}{}", rows.start + 1, rows.end) } else { format!("{a}:{z}") }
}

fn waiting(ui: &mut Ui, doc: &Document) {
    ui.centered_and_justified(|ui| {
        if doc.ready() && doc.view.n_data_rows() == 0 {
            ui.label("Die Datei enthält keine Datenzeilen.");
        } else {
            ui.add(egui::Spinner::new().size(28.0));
        }
    });
}

fn lookup(r: &Raster, x: f64, y: f64) -> Option<f32> {
    let i = (x - r.rect.x0) / (r.rect.x1 - r.rect.x0) * r.w as f64;
    let j = (y - r.rect.y0) / (r.rect.y1 - r.rect.y0) * r.h as f64;
    if i < 0.0 || j < 0.0 || i >= r.w as f64 || j >= r.h as f64 {
        return None;
    }
    Some(r.vals[j as usize * r.w + i as usize]).filter(|v| v.is_finite())
}
