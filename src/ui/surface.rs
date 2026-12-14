//! Heatmap und 3D-Ansicht einer Datei (Zeile = Profil, Spalte = Position).

use super::colors::Map;
use super::gpu::{Camera, Look, Renderer, Vec3, project};
use super::icons;
use super::kit;
use crate::core::calc::{letters, parse_range};
use crate::core::clean::{Clean, Method, Replace, Side, Smooth, Work, smooth};
use crate::core::detect::Kind;
use crate::core::doc::Document;
use crate::core::grid::{self, Agg, GridSpec, Overview, Raster, Rect, Shot};
use crate::core::job::{Job, Poll, Progress, heavy};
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

mod gauge;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Level {
    None,
    Mean,
    Plane,
}

#[derive(Clone, PartialEq)]
struct Want {
    shot: Shot,
    generation: u64,
}

/// Hält das passende Raster zu einer Ansicht bereit: erst grob, dann in voller Auflösung.
#[derive(Default)]
struct Feed {
    want: Option<Want>,
    since: Option<Instant>,
    coarse: Option<(Want, Job<Shown>)>,
    fine: Option<Job<Shown>>,
    fine_done: bool,
    /// Das gezeigte Raster stammt direkt aus der Datei.
    exact: bool,
    raster: Option<Arc<Raster>>,
    /// Kleinster und größter Wert des Rasters
    range: Option<(f32, f32)>,
    version: u64,
    /// Abgebrochen; erst eine andere Ansicht oder „Fortsetzen“ rechnet weiter.
    halted: bool,
}

/// Ein Raster mit seinem Wertebereich; beides entsteht im Hintergrund.
type Shown = Option<(Raster, Option<(f32, f32)>)>;

fn with_range(r: Option<Raster>) -> Shown {
    r.map(|r| {
        let range = r.range();
        (r, range)
    })
}

impl Feed {
    /// `complete`: Die Übersicht enthält schon alle Werte.
    fn request(&mut self, ctx: &egui::Context, want: Want, o: &Arc<Overview>, v: &View, complete: bool) {
        if self.want.as_ref() != Some(&want) {
            self.want = Some(want);
            self.halted = false;
            self.since = Some(Instant::now());
            self.fine = None;
            self.fine_done = false;
            // Ein laufendes Grobbild fertig werden lassen, sonst ruckelt schnelles Zoomen.
            if self.coarse.is_none() {
                self.start_coarse(o);
            }
        }
        let want = self.want.clone().unwrap();
        if let Some((job_want, j)) = &self.coarse {
            match j.poll() {
                Poll::Pending => {}
                Poll::Ready(r) => {
                    let current = *job_want == want;
                    if let Some(r) = r {
                        self.publish(r, false);
                    }
                    self.coarse = None;
                    if !current {
                        self.start_coarse(o);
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
                        self.publish(r, true);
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
        // Solange die ganze Datei ohnehin gelesen wird, lohnen sich nur kleine Ausschnitte.
        let worth = complete || o.profiles(want.shot.rect) < 20_000;
        if worth && self.coarse.is_none() && self.fine.is_none() && !self.fine_done && o.needs_detail(want.shot.rect, want.shot.w, want.shot.h) {
            if settled {
                let (v, o) = (v.clone(), o.clone());
                self.fine = Some(Job::spawn("Details laden", move |p| with_range(o.shot(&want.shot, Some(&v), p))));
            }
            ctx.request_repaint_after(Duration::from_millis(40));
        }
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(10));
        }
    }

    fn start_coarse(&mut self, o: &Arc<Overview>) {
        let (o, w) = (o.clone(), self.want.clone().unwrap());
        let key = w.clone();
        self.coarse = Some((key, Job::spawn("Ansicht berechnen", move |p| with_range(o.shot(&w.shot, None, p)))));
    }

    fn publish(&mut self, (r, range): (Raster, Option<(f32, f32)>), exact: bool) {
        self.range = range;
        self.raster = Some(Arc::new(r));
        self.exact = exact;
        self.version += 1;
    }

    fn busy(&self) -> bool {
        self.coarse.is_some() || self.fine.is_some()
    }

    fn cancel(&mut self) -> bool {
        let on = self.busy();
        if on {
            (self.coarse, self.fine, self.fine_done, self.halted) = (None, None, true, true);
        }
        on
    }
}

/// Ab diesem Betrag gilt eine Grenze des gültigen Bereichs als offen.
const OPEN: f32 = 1e9;
/// Platz für die Farbleiste
const SCALE_W: f32 = 78.0;
/// Mehr Netzpunkte überfordern einfache Grafikkarten.
const MAX_MESH: usize = 6_000_000;

/// Ersatzwert für Aussetzer und der Bereich ohne ihn
type Dropouts = Option<(f32, (f32, f32))>;
type Built = Option<(Overview, Dropouts)>;

/// Sucht in einer frischen Übersicht gleich nach Aussetzern. Nur die rohen Werte verraten sie.
fn with_dropouts(o: Option<Overview>) -> Built {
    o.map(|o| {
        let raw = o.spec.valid == (f32::NEG_INFINITY, f32::INFINITY) && o.spec.clean.is_none();
        let d = if raw { grid::find_dropouts(&o.mean) } else { None };
        (o, d)
    })
}

/// Übersicht, Nullabgleich und Filter, zu denen Ebene und Farbbereich gehören
type PlaneKey = (u64, Level, Arc<Vec<Smooth>>);
type PlaneFit = ([f64; 3], Option<(f32, f32)>);

/// Ausgleichsebene und üblicher Wertebereich einer Übersicht
fn fit_plane(o: &Overview, level: Level, steps: &[Smooth]) -> PlaneFit {
    let mut r = o.sample(o.full(), 600, 600, Agg::Mean);
    let plane = match level {
        Level::None => [0.0; 3],
        Level::Plane => r.plane(),
        Level::Mean => {
            let ok = || r.vals.iter().filter(|v| v.is_finite());
            [ok().map(|v| *v as f64).sum::<f64>() / ok().count().max(1) as f64, 0.0, 0.0]
        }
    };
    r.subtract(plane);
    smooth(&mut r, steps);
    (plane, r.quantiles(0.002))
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
    /// Alle Profile in die Ansicht holen: feinstes Netz, und beim Zusammenfassen zählt die größte Abweichung.
    all: bool,
    /// Auf Heatmap und 3D angewendete Bereinigung
    applied: Option<Clean>,
    /// Einstellungen im Fenster; sie gelten erst nach „Anwenden“.
    clean: Clean,
    /// Fenster „Ausreißer entfernen“ offen?
    clean_open: bool,
    /// Einstellungen beim Öffnen des Fensters, für „Abbrechen“
    clean_before: Option<Clean>,
    /// Einheit der Z-Werte, falls in der Datei oder von Hand angegeben
    z_unit: String,
    /// Profil in der Vorschau des Fensters, als Dateizeile ab Datenbeginn
    probe: u64,
    /// Sucht die stärkste Abweichung für die Vorschau.
    seek: Option<Job<Option<(u64, usize)>>>,
    steps: Arc<Vec<Smooth>>,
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
    /// Einlesen abgebrochen; es beginnt erst auf Wunsch oder mit neuen Einstellungen wieder.
    halted: bool,
    preview_job: Option<Job<Built>>,
    build_job: Option<Job<Built>>,
    /// Datenzeilen der Übersicht, auch solche ohne gültigen Achsenwert
    file_rows: u64,
    generation: u64,
    plane_for: Option<PlaneKey>,
    plane_job: Option<(PlaneKey, Job<PlaneFit>)>,
    plane: [f64; 3],
    auto: Option<(f32, f32)>,
    /// Erkannter Ersatzwert für Aussetzer und passender Gültigkeitsbereich
    dropouts: Dropouts,

    heat: Feed,
    tex: Option<TextureHandle>,
    tex_key: Option<(u64, Map, bool, [u32; 2])>,
    view: Rect,
    reset_view: bool,
    equal: bool,
    cursor: Option<[f64; 2]>,
    /// Messen eingeschaltet, mit allen Rahmen und Punkten
    gauge: Option<gauge::Gauge>,
    cut: Option<(CutKey, Arc<Cut>)>,
    cut_job: Option<(CutKey, Job<Cut>)>,

    solid: Feed,
    mesh_version: u64,
    /// Seit wann die Grafikkarte ein neues Netz bekommt
    meshing: Option<Instant>,
    pub camera: Camera,
    /// Drehpunkt, solange die Maustaste gedrückt ist
    pivot: Option<Vec3>,
    /// Zuletzt angeklickte Stelle der Fläche in Spalten und Zeilen
    spot: Option<[f64; 2]>,
    /// Der letzte Klick traf die Fläche.
    touched: bool,
    region: Rect,
    quality: usize,
    height: f32,
    true_scale: bool,
    shade: bool,
    pub area: egui::Rect,
}

/// Profil- und Längsschnitt
type Cut = (Vec<[f64; 2]>, Vec<[f64; 2]>);
/// Spalte, Zeile, Übersicht, Nullabgleich, Zusammenfassung und Filter eines Schnitts
type CutKey = (u64, u64, u64, u8, u8, Arc<Vec<Smooth>>);

#[derive(Clone)]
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

pub(super) fn num(v: f64) -> String {
    let d = if v == 0.0 { 0 } else { (4 - v.abs().log10().floor() as i32).clamp(0, 6) as usize };
    let s = format!("{v:.d$}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_owned() } else { s };
    s.replace('.', ",")
}

/// Runde Teilungswerte zwischen `a` und `b`.
pub(super) fn ticks(a: f64, b: f64, n: f64, kind: Kind) -> (Vec<f64>, f64) {
    let raw = (b - a) / n;
    if !(raw > 0.0 && raw.is_finite()) {
        return (vec![], 1.0);
    }
    let p = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0].into_iter().map(|m| m * p).find(|s| *s >= raw * 0.999).unwrap_or(p * 10.0);
    let step = if kind.is_time() && raw > 0.5 { super::time_step(raw * 0.7) } else { step };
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
            all: false,
            applied: None,
            clean: Clean::default(),
            clean_open: false,
            clean_before: None,
            z_unit: String::new(),
            probe: 0,
            seek: None,
            steps: Arc::default(),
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
            halted: false,
            preview_job: None,
            build_job: None,
            file_rows: 0,
            generation: 0,
            plane_for: None,
            plane_job: None,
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
            cut: None,
            cut_job: None,
            solid: Feed::default(),
            mesh_version: 0,
            meshing: None,
            camera: Camera::default(),
            pivot: None,
            spot: None,
            gauge: None,
            touched: false,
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
        self.file_rows = data.n_data_rows();
        self.spec.cols.end = self.spec.cols.end.min(doc.view.n_cols());
        self.spec.cols.start = self.spec.cols.start.min(self.spec.cols.end.saturating_sub(1));
        self.z_unit = doc.view.col_unit(self.spec.cols.start);
        let open = |v: f32| if v.abs() >= OPEN { v.signum() * f32::INFINITY } else { v };
        self.spec.valid = if self.use_valid { (open(self.valid.0), open(self.valid.1)) } else { (f32::NEG_INFINITY, f32::INFINITY) };
        self.spec.clean = self.applied;
        // Der Punktabstand geht nur bei versetzten Profilen in das Raster selbst ein.
        let offset = self.spec.x != Axis::Row && self.spec.y != Axis::Row && self.spec.cols.len() > 1;
        self.spec.dx = if offset { self.pitch[0] } else { 1.0 };
        let key = (doc.stamp, self.spec.clone(), self.rows);
        if self.built.as_ref() != Some(&key) {
            let keep = self.built.as_ref().is_some_and(|b| b.0 == key.0 && b.2 == key.2 && b.1.same_layout(&key.1)) && self.layout.is_some();
            self.built = Some(key);
            (self.complete, self.halted) = (false, false);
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
                if let (Some((o, d)), false) = (o, self.complete) {
                    self.adopt(o, d);
                }
            }
            Some(Poll::Failed) => self.preview_job = None,
            _ => {}
        }
        match self.build_job.as_ref().map(Job::poll) {
            Some(Poll::Ready(o)) => {
                self.build_job = None;
                if let Some((o, d)) = o {
                    self.adopt(o, d);
                    self.complete = true;
                }
            }
            Some(Poll::Failed) => self.build_job = None,
            Some(Poll::Pending) => ctx.request_repaint_after(Duration::from_millis(50)),
            None => {}
        }
        match self.plane_job.as_ref().map(|(_, j)| j.poll()) {
            Some(Poll::Ready((plane, auto))) => {
                self.plane_for = self.plane_job.take().map(|j| j.0);
                (self.plane, self.auto) = (plane, auto);
            }
            Some(Poll::Failed) => self.plane_for = self.plane_job.take().map(|j| j.0),
            Some(Poll::Pending) => ctx.request_repaint_after(Duration::from_millis(10)),
            None => {}
        }
        if let (Some(o), None) = (&self.overview, &self.plane_job) {
            let key = (self.generation, self.level, self.steps.clone());
            if self.plane_for.as_ref() != Some(&key) {
                let (o, level, steps) = (o.clone(), self.level, self.steps.clone());
                self.plane_job = Some((key, Job::spawn("Farbbereich bestimmen", move |_| fit_plane(&o, level, &steps))));
                ctx.request_repaint_after(Duration::from_millis(10));
            }
        }
    }

    /// Durchlauf über die ganze Datei, falls einer läuft
    fn reading(&self) -> Option<kit::Busy> {
        use std::sync::atomic::Ordering::Relaxed;
        if let Some(j) = &self.layout_job {
            return Some(kit::Busy::of(j, "Achsen werden eingelesen"));
        }
        let j = self.build_job.as_ref()?;
        let mut b = kit::Busy::of(j, if self.spec.clean.is_some() { "Ausreißer werden entfernt" } else { "Alle Profile werden eingelesen" });
        let (done, total) = (j.progress.done.load(Relaxed), j.progress.total.load(Relaxed));
        if total > 0 {
            b.detail = format!("{} von {} Profilen", super::app::thousands(done.min(total)), super::app::thousands(total));
        }
        Some(b)
    }

    /// Bricht ab, was `work` gerade anzeigt.
    pub fn cancel(&mut self, three_d: bool, gpu: Option<&mut super::gpu::Renderer>) -> Option<&'static str> {
        if self.seek.take().is_some() {
            return Some("Suche abgebrochen.");
        }
        if self.layout_job.is_some() || self.build_job.is_some() {
            (self.layout_job, self.preview_job, self.build_job) = (None, None, None);
            self.halted = true;
            return Some("Einlesen abgebrochen.");
        }
        let feed = if three_d { &mut self.solid } else { &mut self.heat };
        if feed.cancel() {
            return Some("Berechnung abgebrochen.");
        }
        if let Some((key, _)) = self.plane_job.take() {
            self.plane_for = Some(key);
            feed.halted = true;
            return Some("Berechnung abgebrochen.");
        }
        if three_d && gpu.is_some_and(|g| g.cancel()) {
            feed.halted = true;
            return Some("Aufbau des 3D-Netzes abgebrochen.");
        }
        if self.gauge.is_some() {
            return self.cancel_gauge();
        }
        self.cut_job.take()?;
        self.cursor = None;
        Some("Schnitte abgebrochen.")
    }

    /// Nach einem Abbruch ist das Bild unvollständig, bis weitergerechnet wird.
    fn stopped(&self) -> bool {
        self.halted || self.heat.halted || self.solid.halted
    }

    /// Wendet die Einstellungen des Fensters an, nach einem Abbruch auch unverändert noch einmal.
    pub fn apply_clean(&mut self) {
        self.applied = Some(self.clean);
        if self.stopped() {
            self.resume();
        }
    }

    fn resume(&mut self) {
        if self.halted {
            self.built = None;
        }
        self.plane_for = None;
        self.mesh_version = u64::MAX;
        for f in [&mut self.heat, &mut self.solid] {
            (f.want, f.halted) = (None, false);
        }
    }

    /// Hinweis nach einem Abbruch, mit der Möglichkeit weiterzumachen
    fn halted_ui(&mut self, ui: &mut Ui) {
        kit::warn(ui, "Abgebrochen. Das Bild ist nicht vollständig.");
        if ui.button("Fortsetzen").clicked() {
            self.resume();
        }
    }

    /// Was für die gezeigte Ansicht gerade gerechnet wird.
    pub fn work(&self, three_d: bool) -> Option<kit::Busy> {
        if let Some(b) = self.reading() {
            return Some(b);
        }
        let names = || self.steps.iter().map(|s| Smooth::ALL[s.index()].0).collect::<Vec<_>>().join(", ");
        let title = |plain: &str| if self.steps.is_empty() { plain.to_owned() } else { "Glättung und Filter werden gerechnet".to_owned() };
        let feed = if three_d { &self.solid } else { &self.heat };
        let mut b = if let Some(j) = &feed.fine {
            kit::Busy::of(j, title("Einzelne Profile werden nachgeladen"))
        } else if let Some((_, j)) = &feed.coarse {
            kit::Busy::of(j, title("Ansicht wird berechnet"))
        } else if let Some((_, j)) = &self.plane_job {
            kit::Busy::of(j, title("Farbbereich wird bestimmt"))
        } else if let (Some(started), true) = (self.meshing, three_d) {
            let title = "3D-Netz wird aufgebaut".to_owned();
            return Some(kit::Busy { title, detail: "Übergabe an die Grafikkarte".to_owned(), part: None, started });
        } else if let Some(b) = self.gauge_job() {
            b
        } else {
            kit::Busy::of(&self.cut_job.as_ref()?.1, "Schnitte werden berechnet")
        };
        b.detail = names();
        Some(b)
    }

    fn start_build(&mut self, doc: &Document, budget: usize) {
        let Some(l) = self.layout.clone() else { return };
        let (v, s, k) = (self.data(doc), self.spec.clone(), l.clone());
        self.preview_job = Some(Job::spawn("Vorschau", move |_| with_dropouts(grid::preview(&v, &s, &k, 1024))));
        let (v, s) = (self.data(doc), self.spec.clone());
        self.build_job = Some(Job::spawn("Alle Werte einlesen", move |p| heavy(|| with_dropouts(grid::build(&v, &s, &l, budget, p)))));
    }

    /// Übernimmt eine neue Übersicht; bei geänderter Einteilung beginnt die Ansicht von vorn.
    fn adopt(&mut self, o: Overview, dropouts: Dropouts) {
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
            self.gauge = self.gauge.take().map(|_| Default::default());
        }
        // Nur die rohe Übersicht verrät Ersatzwerte.
        if o.spec.valid == (f32::NEG_INFINITY, f32::INFINITY) && o.spec.clean.is_none() && (fresh || self.dropouts.is_none()) {
            self.dropouts = dropouts;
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
        Want { shot: self.shot(rect, w, h), generation: self.generation }
    }

    fn shot(&self, rect: Rect, w: usize, h: usize) -> Shot {
        Shot { rect, w, h, agg: self.agg, plane: self.plane, steps: self.steps.clone() }
    }

    // ---- Einstellungen ---------------------------------------------------------------

    /// Gruppen im Menüband für Heatmap und 3D
    pub fn ribbon(&mut self, ui: &mut Ui, three_d: bool) {
        if three_d {
            kit::group(ui, "Blickrichtung", |ui| {
                let d = Camera::default();
                for (n, icon, yaw, pitch) in [
                    ("Schräg", icons::VIEW_3D, d.yaw, d.pitch),
                    ("Oben", icons::VIEW_TOP, 0.0, 1.57),
                    ("Vorne", icons::VIEW_FRONT, 0.0, 0.0),
                    ("Seite", icons::VIEW_SIDE, std::f32::consts::FRAC_PI_2, 0.0),
                ] {
                    let on = (self.camera.yaw - yaw).abs() < 0.01 && (self.camera.pitch - pitch).abs() < 0.01;
                    if kit::big(ui, icon, n, on).clicked() {
                        self.camera = Camera { yaw, pitch, ..d };
                    }
                }
            });
        } else {
            kit::group(ui, "Ansicht", |ui| {
                if kit::big(ui, icons::FIT, "Alles\nzeigen", false).on_hover_text("Auch per Doppelklick ins Bild").clicked() {
                    self.reset_view = true;
                }
                let r = kit::big(ui, icons::REGION, "Gleicher\nMaßstab", self.equal);
                if r.on_hover_text("X und Y im selben Maßstab zeigen").clicked() {
                    self.equal = !self.equal;
                }
            });
        }
        kit::group(ui, "Profile", |ui| {
            if kit::big(ui, icons::PER_COLUMN, "Alle Profile\nladen", self.all).on_hover_text(ALL_HINT).clicked() {
                self.load_all(!self.all);
            }
            kit::column(ui, |ui| {
                for (a, icon, n, hint) in [
                    (Agg::Mean, icons::MEAN, "Mittelwert", "Fallen mehrere Profile auf eine Bildzeile, wird ihr Mittelwert gezeigt."),
                    (Agg::Min, icons::LOW, "Minimum", "Fallen mehrere Profile auf eine Bildzeile, wird ihr kleinster Wert gezeigt."),
                    (Agg::Max, icons::HIGH, "Maximum", "Fallen mehrere Profile auf eine Bildzeile, wird ihr größter Wert gezeigt."),
                ] {
                    if kit::small(ui, icon, n, self.agg == a).on_hover_text(hint).clicked() {
                        self.set_agg(a, three_d);
                    }
                }
            });
            kit::column(ui, |ui| {
                if kit::small(ui, icons::OUTLIER, "Abweichung", self.agg == Agg::Peak).on_hover_text(PEAK_HINT).clicked() {
                    self.set_agg(Agg::Peak, three_d);
                }
            });
        });
        kit::group(ui, "Daten aufbereiten", |ui| {
            let r = kit::big(ui, icons::OUTLIER, "Ausreißer\nentfernen", self.applied.is_some());
            if r.on_hover_text("Methode, Schwelle und Ersatzwerte einstellen, mit Vorschau an einem Profil").clicked() {
                self.clean_open = true;
            }
            for (smoothers, icon, n, hint) in [
                (true, icons::FILTER, "Glätten\n⏷", "Mittelwert, Gauß, Median oder Savitzky-Golay über die Fläche"),
                (false, icons::SPECTRUM, "Filter\n⏷", "Tiefpass, Hochpass oder Bandpass nach Wellenlänge"),
            ] {
                let used = self.steps.iter().any(|s| (s.index() < Smooth::SMOOTHERS) == smoothers);
                let b = kit::big(ui, icon, n, used).on_hover_text(hint);
                if let Some(Some(s)) = kit::menu(&b, |ui| smooth_menu(ui, smoothers)) {
                    Arc::make_mut(&mut self.steps).push(s);
                }
            }
        });
        kit::group(ui, "Nullabgleich", |ui| {
            kit::column(ui, |ui| {
                for (l, icon, n, hint) in [
                    (Level::None, icons::CLOSE, "Aus", "Werte wie in der Datei"),
                    (Level::Mean, icons::MEAN, "Mittelwert", "Zieht den Mittelwert aller Werte ab"),
                    (Level::Plane, icons::PLANE, "Ebene", "Entfernt Schieflage durch eine Ausgleichsebene"),
                ] {
                    if kit::small(ui, icon, n, self.level == l).on_hover_text(hint).clicked() {
                        self.level = l;
                    }
                }
            });
        });
        self.gauge_button(ui);
    }

    /// Wie viele Profile zu sehen sind und was mit den übrigen geschieht.
    pub fn strip(&mut self, ui: &mut Ui, three_d: bool) {
        if self.measuring() && !self.stopped() {
            self.gauge_strip(ui, three_d);
            return;
        }
        let c = self.cover(three_d);
        kit::row(ui, |ui| {
            if self.halted || (if three_d { &self.solid } else { &self.heat }).halted {
                self.halted_ui(ui);
                return;
            }
            let Some(c) = c else {
                ui.label("Profile werden gelesen …");
                return;
            };
            let (w, rows) = (c.word, &c.rows);
            let n = super::app::thousands;
            let merged = rows.merged() || c.cols.as_ref().is_some_and(Dim::merged);
            let (color, text) = if rows.read < rows.seen {
                let t = format!("Vorschau: {} von {} {w} im Bild, {} fehlen noch", n(rows.read), n(rows.seen), n(rows.seen - rows.read));
                (ui.visuals().warn_fg_color, t)
            } else if merged {
                let part = |d: &Dim, w: &str, line: &str| {
                    if d.merged() { format!("{} {w}, je {} pro {line}", n(d.seen), per_text(d.per())) } else { format!("{} {w} einzeln", n(d.seen)) }
                };
                let mut t = part(rows, w, c.line);
                if let Some(d) = &c.cols {
                    t += &format!("  ·  {}", part(d, "Spalten", if three_d { "Netzpunkt" } else { "Bildpunkt" }));
                }
                (kit::of(ui).accent, format!("{t}  ·  gezeigt wird {}", self.how()))
            } else {
                let cols = c.cols.as_ref().map(|d| format!(" und {} Spalten", n(d.seen))).unwrap_or_default();
                (Color32::from_rgb(0x2e, 0x9e, 0x5b), format!("Vollständig: alle {} {w}{cols} im Ausschnitt einzeln gezeigt", n(rows.seen)))
            };
            let (color, text) = if c.lost > 0 {
                (ui.visuals().warn_fg_color, format!("{} {w} ohne gültigen Achsenwert fehlen  ·  {text}", n(c.lost)))
            } else {
                (color, text)
            };
            let (dot, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 4.5, color);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if merged && !self.all && ui.button("Alle Profile laden").on_hover_text(ALL_HINT).clicked() {
                    self.load_all(true);
                }
                if let Some((a, b)) = c.range {
                    ui.label(RichText::new(format!("Z {} bis {} {}", num(a as f64), num(b as f64), self.z_unit).trim_end()).weak())
                        .on_hover_text("Kleinster und größter gezeigter Wert");
                }
                if c.loading {
                    ui.add(egui::Spinner::new().size(13.0));
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let out = if rows.all > rows.seen { format!("  ({} {w} außerhalb)", n(rows.all - rows.seen)) } else { String::new() };
                    let r = ui.add(egui::Label::new(text + &out).truncate());
                    if merged && self.agg == Agg::Mean {
                        r.on_hover_text("Einzelne Spitzen können im Mittelwert untergehen. „Alle Profile laden“ macht sie sichtbar.");
                    }
                });
            });
        });
    }

    fn cover(&self, three_d: bool) -> Option<Cover> {
        let (o, feed) = (self.overview.as_ref()?, if three_d { &self.solid } else { &self.heat });
        let r = feed.raster.as_ref()?;
        let (full, flip) = (o.full(), o.layout.flipped());
        let (rect, w, h) = if flip { (r.rect.swap(), r.h, r.w) } else { (r.rect, r.w, r.h) };
        // Die Übersicht löst höchstens ihre eigenen Zellen auf.
        let lines = |n: usize, span: f64, f: f64| if feed.exact { n as f64 } else { (span / f).ceil().min(n as f64) }.max(1.0);
        let (all, seen) = (o.profiles(full), o.profiles(r.rect).min(o.profiles(full)));
        let cells = lines(h, rect.y1 - rect.y0, o.fy);
        let read = if self.complete || feed.exact { seen } else { seen.min(cells as u64) };
        let rows = Dim { all, seen, read, lines: (cells as u64).min(seen.max(1)) };
        let cloud = matches!(o.layout.form, Form::Cloud(_));
        let cols = (!cloud).then(|| {
            let all = o.spec.cols.len() as u64;
            let seen = ((rect.x1.ceil() - rect.x0.floor()).max(1.0) as u64).min(all);
            Dim { all, seen, read: seen, lines: (lines(w, rect.x1 - rect.x0, o.fx) as u64).min(seen.max(1)) }
        });
        Some(Cover {
            lost: self.file_rows.saturating_sub(rows.all),
            rows,
            cols,
            loading: (!self.complete && !self.halted) || feed.busy(),
            word: if cloud { "Zeilen" } else { "Profile" },
            line: if three_d { "Netzzeile" } else { "Bildzeile" },
            range: feed.range,
        })
    }

    /// Welcher Wert für zusammengefasste Profile steht
    fn how(&self) -> &'static str {
        match self.agg {
            Agg::Mean => "der Mittelwert",
            Agg::Min => "der kleinste Wert",
            Agg::Max => "der größte Wert",
            Agg::Peak => "die größte Abweichung",
        }
    }

    /// Feinstes Netz und zunächst der Wert, der keine Spitze verschluckt
    fn load_all(&mut self, on: bool) {
        self.all = on;
        self.agg = if on { Agg::Peak } else { Agg::Mean };
    }

    fn set_agg(&mut self, a: Agg, three_d: bool) {
        self.agg = a;
        // Ohne Netz besteht „Alle Profile laden“ nur aus der größten Abweichung.
        self.all &= three_d || a == Agg::Peak;
    }

    /// Aufstellung, wie viele Profile und Spalten zu sehen, zusammengefasst oder noch nicht gelesen sind
    fn cover_ui(&mut self, ui: &mut Ui, three_d: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(c) = self.cover(three_d) else {
            kit::note(ui, "Die Datei wird eingelesen …");
            return;
        };
        let n = super::app::thousands;
        // Während des Einlesens zählt, was der Durchlauf schon geschafft hat.
        let running = self.build_job.as_ref().map(|j| j.progress.done.load(Relaxed).min(c.rows.all));
        let dims = [Some(&c.rows), c.cols.as_ref()];
        let table = |ui: &mut Ui, label: &str, hint: &str, strong: bool, get: &dyn Fn(usize, &Dim) -> String| {
            let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), kit::ROW - 4.0), Sense::hover());
            let font = if strong { kit::bold(13.0) } else { FontId::proportional(13.0) };
            let (p, ink) = (ui.painter(), ui.visuals().text_color());
            p.text(rect.left_center(), Align2::LEFT_CENTER, label, font.clone(), ink);
            for (k, d) in dims.iter().enumerate() {
                let x = rect.max.x - if k == 0 { 72.0 } else { 0.0 };
                p.text(pos2(x, rect.center().y), Align2::RIGHT_CENTER, d.map_or("–".to_owned(), |d| get(k, d)), font.clone(), ink);
            }
            p.hline(rect.x_range(), rect.max.y + 2.0, Stroke::new(1.0, kit::of(ui).line));
            if !hint.is_empty() {
                r.on_hover_text(hint);
            }
        };
        table(ui, "", "", true, &|k, _| if k == 0 { c.word.to_owned() } else { "Spalten".to_owned() });
        table(ui, "Insgesamt", "In der Datei oder im gewählten Bereich", false, &|k, d| n(d.all + if k == 0 { c.lost } else { 0 }));
        if c.lost > 0 {
            let hint = "In diesen Zeilen fehlt ein gültiger Wert für die X- oder Y-Achse, z. B. eine lesbare Uhrzeit. Sie haben deshalb keinen Platz im Bild.";
            table(ui, "Ohne Achsenwert", hint, true, &|k, _| n(if k == 0 { c.lost } else { 0 }));
        }
        table(ui, "Im Ausschnitt", "So viele liegen im gezeigten Ausschnitt.", false, &|_, d| n(d.seen));
        table(ui, "Außerhalb", "Durch Hineinzoomen oder den Ausschnitt gerade nicht zu sehen", false, &|_, d| n(d.all - d.seen));
        if c.rows.read < c.rows.seen {
            table(ui, "Schon eingelesen", "Fortschritt des Durchlaufs über die ganze Datei", false, &|k, d| {
                n(if k == 0 { running.unwrap_or(d.read) } else { d.read })
            });
            table(ui, "Davon im Bild", "Stichproben, aus denen die Vorschau besteht", false, &|_, d| n(d.read));
            table(ui, "Fehlen im Bild", "Wird ergänzt, sobald alles eingelesen ist", true, &|_, d| n(d.seen - d.read));
            return;
        }
        table(ui, "Weggelassen", "Im Ausschnitt nicht berücksichtigt", false, &|_, d| n(d.seen - d.read));
        let points = if three_d { "Punkte im Netz" } else { "Punkte im Bild" };
        table(ui, points, "So viele Zeilen und Spalten hat die Darstellung.", false, &|_, d| n(d.lines));
        table(ui, "Je Punkt vereint", "So viele fallen auf einen Punkt der Darstellung. Bei 1 ist jeder Wert einzeln zu sehen.", true, &|_, d| {
            per_text(d.per())
        });
        ui.add_space(2.0);
        let merged: Vec<String> = [(&Some(&c.rows), c.word), (&c.cols.as_ref(), "Spalten")]
            .iter()
            .filter_map(|(d, w)| d.filter(|d| d.merged()).map(|_| (*w).to_owned()))
            .collect();
        if let (true, Some(full)) = (three_d, self.overview.as_ref().map(|o| o.full()).filter(|f| *f != self.region)) {
            if kit::buttons(ui, &[("Ganze Datei zeigen", "Hebt den Ausschnitt wieder auf", true)]).is_some() {
                self.region = full;
                self.camera.target = Vec3::ZERO;
            }
        }
        if merged.is_empty() {
            kit::note(ui, "Jeder Wert im Ausschnitt ist einzeln zu sehen.");
            return;
        }
        kit::note(ui, format!("Kein Wert fehlt, aber {} teilen sich Punkte. Gezeigt wird je Punkt:", merged.join(" und ")));
        let mut agg = self.agg;
        let mut hit = kit::choice(ui, &mut agg, &[(Agg::Mean, "Mittelwert", ""), (Agg::Peak, "Größte Abweichung", PEAK_HINT)]);
        hit |= kit::choice(ui, &mut agg, &[(Agg::Min, "Minimum", ""), (Agg::Max, "Maximum", "")]);
        if hit {
            self.set_agg(agg, three_d);
        }
        if !self.all && kit::buttons(ui, &[("Alle Profile laden", ALL_HINT, true)]).is_some() {
            self.load_all(true);
        }
        if c.rows.merged() {
            if !three_d {
                kit::note(ui, format!("Zoome hinein auf höchstens {} {}, um sie einzeln zu sehen.", n(c.rows.lines), c.word));
                return;
            }
            let t = format!("{} {} einzeln ansehen", n(c.rows.lines), c.word);
            let hint =
                "Mehr passen nicht in ein 3D-Netz. Verkleinert den Ausschnitt auf die Umgebung der zuletzt angeklickten Stelle, sonst auf die Mitte.";
            if kit::buttons(ui, &[(&t, hint, true)]).is_some() {
                self.single(c.rows.lines as f64 / c.rows.seen.max(1) as f64);
            }
        }
    }

    /// Verkleinert den 3D-Ausschnitt entlang der Profile auf den Anteil `part`.
    fn single(&mut self, part: f64) {
        let Some(o) = &self.overview else { return };
        let (full, flip, r) = (o.full(), o.layout.flipped(), &mut self.region);
        let spot = self.spot.unwrap_or([(r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0]);
        let (a, b, mid, end) = if flip { (&mut r.x0, &mut r.x1, spot[0], full.x1) } else { (&mut r.y0, &mut r.y1, spot[1], full.y1) };
        let span = ((*b - *a) * part).floor().max(2.0).min(end);
        *a = (mid - span / 2.0).round().clamp(0.0, end - span);
        *b = *a + span;
        self.camera.target = Vec3::ZERO;
    }

    #[cfg(test)]
    pub fn counts(&self) -> (u64, u64, u64, f64) {
        self.cover(false).map(|c| (c.rows.seen, c.rows.read, c.rows.all - c.rows.seen, c.rows.per())).unwrap()
    }
    #[cfg(test)]
    pub fn covered(&self) -> bool {
        self.cover(false).is_some() && self.progress().is_none()
    }
    #[cfg(test)]
    pub fn lost(&self) -> u64 {
        self.cover(false).unwrap().lost
    }
    #[cfg(test)]
    pub fn set_all(&mut self, on: bool) {
        self.load_all(on);
    }
    #[cfg(test)]
    pub fn set_clean(&mut self, c: Clean) {
        (self.applied, self.clean) = (Some(c), c);
    }

    #[cfg(test)]
    pub fn open_clean(&mut self) {
        self.clean_open = true;
    }

    pub fn side_panel(&mut self, ui: &mut Ui, doc: &Document, three_d: bool, marked: (Range<u64>, Range<usize>)) {
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            if self.measuring() {
                self.gauge_panel(ui);
            }
            kit::section(ui, "umfang", "Was ist zu sehen?", true, |ui| self.cover_ui(ui, three_d));
            kit::section(ui, "z", "Z-Werte", true, |ui| {
                let id = ui.make_persistent_id("bereich");
                if !ui.memory(|m| m.has_focus(id)) && self.range_error.is_none() {
                    self.range_text = self.range(doc);
                }
                let mut go = None;
                let hint = "Erste und letzte Zelle der Messwerte wie in Excel, z. B. A22:Z500. Nur Spalten gehen auch: A:Z. Enter übernimmt.";
                kit::prop(ui, "Bereich", hint, |ui| {
                    let t = egui::TextEdit::singleline(&mut self.range_text).id(id).hint_text("A22:Z500");
                    if kit::wide(ui, t).on_hover_text(hint).lost_focus() {
                        go = Some(self.range_text.clone());
                    }
                });
                let (mr, mc) = marked;
                let mark = "Markiere die Werte in der Tabelle und übernimm sie hier als Bereich.";
                let auto = "Bereich und Achsen wieder automatisch bestimmen";
                match kit::buttons(ui, &[("Markierung", mark, mc.len() > 1 || mr.end - mr.start > 1), ("Erkennen", auto, true)]) {
                    Some(0) => go = Some(range_text(&mr, &mc)),
                    Some(_) => {
                        let s = layout::guess(&doc.view);
                        go = Some(range_text(&(0..1), &s.cols));
                        (self.spec.x, self.spec.y) = (s.x, s.y);
                    }
                    None => {}
                }
                if let Some(t) = go {
                    self.range_error = self.set_range(doc, &t).err();
                }
                if let Some(e) = &self.range_error {
                    kit::error(ui, e);
                }
                if doc.view.fmt.header_row.is_some() {
                    let c = &self.spec.cols;
                    let last = c.end.max(1) - 1;
                    kit::prop(ui, "Spalten", "", |ui| ui.label(super::app::thousands(c.len() as u64)));
                    kit::prop(ui, "von", "", |ui| ui.add(egui::Label::new(doc.view.col_name(c.start)).truncate()));
                    if c.len() > 1 {
                        kit::prop(ui, "bis", "", |ui| ui.add(egui::Label::new(doc.view.col_name(last)).truncate()));
                    }
                }
            });
            let many = self.spec.cols.len() > 1;
            kit::section(ui, "achsen", "Achsen und Abstände", true, |ui| {
                let place = "Nummer der Z-Spalte";
                let (x_own, y_own) = (self.spec.x != Axis::Row, self.spec.y != Axis::Row);
                let mut changed = super::axis_picker(ui, "X-Achse", &doc.view, &mut self.spec.x, place);
                changed |= super::axis_picker(ui, "Y-Achse", &doc.view, &mut self.spec.y, if x_own && !y_own { place } else { "Zeilennummer" });
                if changed {
                    self.axis_error = None;
                }
                if let Some(e) = &self.axis_error {
                    kit::warn(ui, e);
                }
                if !(x_own && y_own) || many {
                    kit::prop(ui, "Abstand X", "Abstand zweier Z-Spalten, z. B. Punktabstand des Scanners in mm", |ui| {
                        kit::wide(ui, super::num(&mut self.pitch[0]).speed(0.001).range(1e-9..=1e9).max_decimals(9).update_while_editing(false));
                    });
                }
                if !x_own && !y_own {
                    kit::prop(ui, "Abstand Y", "Abstand zweier Zeilen, z. B. Vorschub je Profil in mm", |ui| {
                        kit::wide(ui, super::num(&mut self.pitch[1]).speed(0.001).range(1e-9..=1e9).max_decimals(9));
                    });
                }
                if !(x_own && y_own) {
                    kit::prop(ui, "Einheit", "Einheit der Abstände", |ui| kit::wide(ui, egui::TextEdit::singleline(&mut self.unit).hint_text("mm")));
                }
                let hint = match (x_own, y_own) {
                    (true, true) if many => "Jede Zeile beginnt am Punkt (X, Y), weitere Z-Spalten folgen in X.",
                    (true, true) => "Jede Zeile ist ein Messpunkt (X, Y, Z).",
                    (true, false) => "Gedreht: Jede Zeile steht senkrecht über ihrem X-Wert.",
                    _ => "",
                };
                if !hint.is_empty() {
                    kit::note(ui, hint);
                }
                if matches!(self.layout.as_ref().map(|l| &l.form), Some(Form::Cloud(c)) if c.scattered) {
                    kit::note(ui, "Kleine Lücken zwischen den Messpunkten sind aus den Nachbarn gefüllt.");
                }
            });
            let alert = self.dropouts.is_some() && !self.use_valid;
            kit::section(ui, "ausreisser", if alert { "Ausreißer und Aussetzer ⚠" } else { "Ausreißer und Aussetzer" }, true, |ui| {
                if let (Some((code, valid)), true) = (self.dropouts, alert) {
                    kit::warn(ui, format!("Der Wert {} kommt mehrfach vor und sieht nach Aussetzern aus.", num(code as f64)));
                    if kit::buttons(ui, &[("Aussetzer ausblenden", "", true)]).is_some() {
                        self.hide_dropouts(valid);
                    }
                }
                let hint = "Blendet alles außerhalb des Bereichs aus, z. B. −999 bei Aussetzern des Sensors";
                kit::check_row(ui, &mut self.use_valid, "Nur gültige Werte", hint);
                if self.use_valid {
                    let (mut a, mut b) = self.valid;
                    kit::prop(ui, "Gültig von", hint, |ui| {
                        kit::span(ui, |ui, k| {
                            let end = if k == 0 { -OPEN } else { OPEN } as f64;
                            let d = super::num(if k == 0 { &mut a } else { &mut b }).speed(0.1).update_while_editing(false);
                            let d = d.custom_formatter(|v, dec| if v.abs() >= OPEN as f64 { "offen".into() } else { super::fmt_num(v, dec) });
                            ui.add(d.custom_parser(move |t| if matches!(t.trim(), "" | "offen") { Some(end) } else { super::parse_num(t) }))
                                .on_hover_text("Leer lassen: keine Grenze")
                        })
                    });
                    self.valid = (a, b);
                }
                match &self.applied {
                    Some(c) => {
                        kit::prop(ui, "Ausreißer", "", |ui| ui.add(egui::Label::new(Method::ALL[c.method.index()].0).truncate()));
                        self.removed_row(ui);
                    }
                    None => kit::prop(ui, "Ausreißer", "", |ui| {
                        ui.label("werden gezeigt");
                    }),
                }
                let edit = ("Einstellungen …", "Methode, Schwelle, Richtung und Ersatzwerte mit Vorschau", true);
                let off = ("Nicht anwenden", "Wieder die Werte aus der Datei zeigen", self.applied.is_some());
                match kit::buttons(ui, &[edit, off]) {
                    Some(0) => self.clean_open = true,
                    Some(_) => self.applied = None,
                    None => {}
                }
            });
            kit::section(ui, "filter", "Glätten und filtern", true, |ui| self.steps_ui(ui));

            kit::section(ui, "farben", "Farben", true, |ui| {
                kit::prop(ui, "Farbskala", "", |ui| {
                    kit::combo(ui, "farbskala", self.map.name(), |ui| {
                        for (m, n) in Map::ALL {
                            ui.selectable_value(&mut self.map, m, n);
                        }
                    });
                });
                kit::check_row(ui, &mut self.reverse, "Farben umkehren", "Vertauscht die Farben für hohe und niedrige Werte.");
                let lim = self.limits();
                let hint = "Verteilt die Farben über die Werte der Messung. Ausschalten, um Anfang und Ende selbst festzulegen, etwa zum Vergleich zweier Dateien.";
                if kit::check_row(ui, &mut self.auto_range, "Farbbereich automatisch", hint).changed() && !self.auto_range {
                    self.range = lim;
                }
                let (mut a, mut b) = if self.auto_range { lim } else { self.range };
                let speed = ((lim.1 - lim.0) / 300.0).max(1e-6);
                ui.add_enabled_ui(!self.auto_range, |ui| {
                    kit::prop(ui, "Von", "Z-Werte an den Enden der Farbskala", |ui| {
                        kit::span(ui, |ui, k| ui.add(super::num(if k == 0 { &mut a } else { &mut b }).speed(speed).max_decimals(4)))
                    });
                });
                if !self.auto_range {
                    self.range = (a, b);
                }
            });

            if three_d {
                kit::section(ui, "darstellung", "Darstellung", true, |ui| {
                    ui.add_enabled_ui(!self.true_scale, |ui| {
                        kit::prop(ui, "Überhöhung", "Höhe der Fläche im Verhältnis zur längeren Seite", |ui| {
                            ui.spacing_mut().slider_width = (ui.available_width() - 56.0).max(40.0);
                            let s = egui::Slider::new(&mut self.height, 0.02..=1.5).custom_parser(super::parse_num);
                            ui.add(s.custom_formatter(super::fmt_num).max_decimals(2));
                        });
                    });
                    let hint = "X, Y und Z im selben Maßstab. Dafür müssen Abstand X und Y in der Einheit der Z-Werte angegeben sein.";
                    kit::check_row(ui, &mut self.true_scale, "Maßstäblich", hint);
                    kit::check_row(ui, &mut self.shade, "Schattierung", "Beleuchtet die Fläche von der Seite, damit Kanten und kleine Unebenheiten hervortreten.");
                    ui.add_enabled_ui(!self.all, |ui| {
                        kit::prop(ui, "Netz", "Beim Heranzoomen wird das Netz von selbst feiner.", |ui| {
                            kit::choice(ui, &mut self.quality, &[(400, "schnell", ""), (700, "mittel", ""), (1400, "fein", "")])
                        });
                    });
                    kit::note(ui, "Links ziehen: um die angeklickte Stelle drehen. Mittlere oder rechte Taste: verschieben. Mausrad: zoomen.");
                });
                kit::section(ui, "ausschnitt", "Ausschnitt", false, |ui| self.region_ui(ui));
            } else {
                kit::section(ui, "bedienung", "Bedienung", false, |ui| {
                    kit::note(
                        ui,
                        "Ziehen: verschieben. Mausrad: zoomen. Klick: Profil- und Längsschnitt an dieser Stelle. Doppelklick: alles zeigen.",
                    );
                });
            }
        });
    }

    fn removed_row(&self, ui: &mut Ui) {
        let Some(o) = self.overview.as_ref().filter(|o| o.spec.clean.is_some() && self.complete) else {
            kit::prop(ui, "Entfernt", "", |ui| ui.label("wird gezählt …"));
            return;
        };
        let all = (o.profiles(o.full()) * o.spec.cols.len() as u64).max(1);
        let share = super::fmt_num(o.removed as f64 * 100.0 / all as f64, 0..=3);
        kit::prop(ui, "Entfernt", "Entfernte Werte in der ganzen Datei", |ui| {
            ui.label(format!("{} Werte ({share} %)", super::app::thousands(o.removed)))
        });
    }

    fn region_ui(&mut self, ui: &mut Ui) {
        let full = self.overview.as_ref().map_or(self.region, |o| o.full());
        let Some(axes) = self.overview.as_ref().map(|o| self.axes(&o.layout)) else { return };
        let r = &mut self.region;
        let parts = [(&mut r.x0, &mut r.x1, full.x1), (&mut r.y0, &mut r.y1, full.y1)];
        for (k, (a, b, max)) in parts.into_iter().enumerate() {
            let ax = &axes[k];
            // Nummern zählen in ganzen Schritten, Spaltenwerte in ihrer eigenen Einheit.
            let own = ax.index.is_none();
            let show = |u: f64| if own { ax.value(u) } else { u };
            let min = (max * 0.001).max(if own { 1e-6 } else { 2.0 }).min(max);
            let speed = (show(max) - show(0.0)) / 1000.0;
            let (a_max, b_min) = ((*b - min).max(0.0), (*a + min).min(max));
            kit::prop_w(ui, 24.0, ["X", "Y"][k], &ax.name, |ui| {
                kit::span(ui, |ui, i| {
                    let (lo, v, hi) = if i == 0 { (0.0, &mut *a, a_max) } else { (b_min, &mut *b, max) };
                    let mut t = show(*v);
                    let mut d = super::num(&mut t).range(show(lo)..=show(hi)).speed(speed).max_decimals(if own { 4 } else { 0 });
                    if ax.kind.is_time() {
                        d = d.custom_formatter(move |v, _| super::fmt_time(v, 1.0)).custom_parser(move |t| {
                            let t = crate::core::parse::parse_time(t.as_bytes())?;
                            // Nur eine Uhrzeit getippt: Tag des Anfangs beibehalten
                            Some(if t < 86400.0 { (show(0.0) / 86400.0).floor() * 86400.0 + t } else { t })
                        });
                    }
                    let r = ui.add(d);
                    if r.changed() {
                        *v = if own { ax.unit(t) } else { t }.clamp(lo, hi.max(lo));
                    }
                    r
                })
            });
        }
        match kit::buttons(ui, &[("Alles", "", true), ("Wie Heatmap", "Übernimmt den in der Heatmap gezoomten Bereich", true)]) {
            Some(0) => self.region = full,
            Some(_) => {
                let v = self.view;
                let r = Rect { x0: v.x0.max(0.0).floor(), x1: v.x1.min(full.x1).ceil(), y0: v.y0.max(0.0).floor(), y1: v.y1.min(full.y1).ceil() };
                if r.x1 - r.x0 >= 2.0 && r.y1 - r.y0 >= 2.0 {
                    self.region = r;
                }
            }
            None => {}
        }
    }

    /// Kette der Glättungen und Filter
    fn steps_ui(&mut self, ui: &mut Ui) {
        let mut steps = (*self.steps).clone();
        let mut act = None;
        for (i, s) in steps.iter_mut().enumerate() {
            let (name, _, hint) = Smooth::ALL[s.index()];
            let a = kit::card(ui, &format!("{}. {name}", i + 1), i > 0, |ui| {
                let size = |ui: &mut Ui, v: &mut [f64; 2], what: &str| {
                    let hint = format!("{hint} Angabe in Messpunkten; 1 lässt diese Richtung aus.");
                    for (k, axis) in ["X", "Y"].into_iter().enumerate() {
                        kit::prop_w(ui, 104.0, &format!("{what} {axis}"), &hint, |ui| {
                            kit::wide(ui, super::num(&mut v[k]).range(1.0..=1e6).speed(0.2).max_decimals(0).update_while_editing(false));
                        });
                    }
                };
                match s {
                    Smooth::Mean(v) | Smooth::Gauss(v) | Smooth::Median(v) => size(ui, v, "Fenster"),
                    Smooth::Lowpass(v) | Smooth::Highpass(v) => size(ui, v, "Wellenlänge"),
                    Smooth::SavGol { size: v, order } => {
                        size(ui, v, "Fenster");
                        kit::prop_w(ui, 104.0, "Ordnung", "Grad des Polynoms", |ui| kit::wide(ui, super::num(order).range(1..=6)));
                    }
                    Smooth::Bandpass { short, long } => {
                        for (v, n) in [(short, "Kürzeste Welle"), (long, "Längste Welle")] {
                            kit::prop_w(ui, 104.0, n, hint, |ui| {
                                kit::wide(ui, super::num(v).range(1.0..=1e6).speed(0.2).update_while_editing(false))
                            });
                        }
                    }
                }
            });
            if let Some(a) = a {
                act = Some((i, a));
            }
        }
        match act {
            Some((i, kit::CardAct::Remove)) => {
                steps.remove(i);
            }
            Some((i, kit::CardAct::Up)) => steps.swap(i, i - 1),
            None => {}
        }
        let b = kit::wide(ui, egui::Button::new("Schritt hinzufügen ⏷"));
        if let Some(Some(s)) = kit::menu(&b, |ui| {
            let a = smooth_menu(ui, true);
            ui.separator();
            a.or(smooth_menu(ui, false))
        }) {
            steps.push(s);
        }
        if steps != *self.steps {
            self.steps = Arc::new(steps);
        }
    }

    /// Fenster „Ausreißer entfernen“ mit Vorschau an einem Profil
    pub fn windows(&mut self, ctx: &egui::Context, doc: &Document) {
        if !self.clean_open {
            return;
        }
        if self.clean_before.is_none() {
            self.clean_before = Some(self.clean);
        }
        let (mut open, mut close) = (true, false);
        let mid = pos2(470.0, ctx.content_rect().center().y);
        let mut plot = None;
        kit::window_at(ctx, "Ausreißer entfernen", 600.0, mid).resizable(true).open(&mut open).show(ctx, |ui| {
            const L: f32 = 170.0;
            let c = &mut self.clean;
            kit::prop_w(ui, L, "Methode", "", |ui| {
                kit::combo(ui, "methode", Method::ALL[c.method.index()].0, |ui| {
                    for (n, m, hint) in Method::ALL {
                        if ui.selectable_label(m.index() == c.method.index(), n).on_hover_text(hint).clicked() && m.index() != c.method.index() {
                            c.method = m;
                            if let (Method::Spike { height, .. }, Some((a, b))) = (&mut c.method, self.auto) {
                                // Ein Zehntel der üblichen Spanne als Anfang
                                *height = format!("{:.1e}", (b - a) / 10.0).parse().unwrap_or(1.0);
                            }
                        }
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.add_space(L + 6.0);
                ui.vertical(|ui| {
                    ui.set_min_height(34.0);
                    kit::note(ui, Method::ALL[c.method.index()].2);
                });
            });
            let width =
                "Nachbarpunkte im Profil, aus denen Median und Streuung bestimmt werden. Muss mehr als doppelt so breit sein wie ein Ausreißer.";
            let sigma = "Kleiner: mehr Werte gelten als Ausreißer. Üblich sind 3 bis 5.";
            match &mut c.method {
                Method::Hampel { window, limit } => {
                    kit::prop_w(ui, L, "Fensterbreite in Punkten", width, |ui| {
                        kit::wide(ui, super::num(window).range(3..=1001).update_while_editing(false))
                    });
                    kit::prop_w(ui, L, "Schwelle in Streuungen (σ)", sigma, |ui| {
                        kit::wide(ui, super::num(limit).range(0.5..=100.0).speed(0.02).max_decimals(2).update_while_editing(false))
                    });
                }
                Method::Mad { limit } | Method::Sigma { limit } => {
                    kit::prop_w(ui, L, "Schwelle in Streuungen (σ)", sigma, |ui| {
                        kit::wide(ui, super::num(limit).range(0.5..=100.0).speed(0.02).max_decimals(2).update_while_editing(false))
                    });
                }
                Method::Iqr { factor } => {
                    kit::prop_w(ui, L, "Faktor für den Quartilsabstand", "1,5 für Ausreißer, 3 für extreme Ausreißer", |ui| {
                        kit::wide(ui, super::num(factor).range(0.1..=100.0).speed(0.02).max_decimals(2).update_while_editing(false))
                    });
                }
                Method::Spike { height, width } => {
                    kit::prop_w(ui, L, "Mindesthöhe der Spitze", "In der Einheit der Z-Werte", |ui| {
                        kit::wide(ui, super::num(height).range(1e-6..=1e9).speed(0.01).update_while_editing(false))
                    });
                    kit::prop_w(ui, L, "Größte Breite in Punkten", "Breitere Erhebungen bleiben als echte Form stehen.", |ui| {
                        kit::wide(ui, super::num(width).range(1..=1000).update_while_editing(false))
                    });
                }
            }
            kit::prop_w(ui, L, "Richtung", "", |ui| {
                kit::choice(ui, &mut c.side, &[(Side::Both, "Beide", ""), (Side::Up, "Nur nach oben", ""), (Side::Down, "Nur nach unten", "")])
            });
            kit::prop_w(ui, L, "Kleinste Abweichung", "Kleinere Abweichungen bleiben immer stehen, auch bei sehr glatten Profilen.", |ui| {
                kit::wide(ui, super::num(&mut c.tolerance).range(0.0..=1e9).speed(0.005).update_while_editing(false))
            });
            kit::prop_w(ui, L, "Nachbarn mit entfernen", "So viele Punkte links und rechts jedes Ausreißers werden mit entfernt.", |ui| {
                kit::wide(ui, super::num(&mut c.grow).range(0..=100).update_while_editing(false))
            });
            kit::prop_w(ui, L, "Ersetzen durch", "", |ui| {
                let items = [
                    (Replace::Linear, "Verbinden", "Gerade zwischen den gültigen Nachbarn"),
                    (Replace::Median, "Median", "Median der nächsten gültigen Nachbarn"),
                    (Replace::Limit, "Grenzwert", "Auf die überschrittene Grenze setzen"),
                    (Replace::Gap, "Lücke", "Wert weglassen"),
                ];
                kit::choice(ui, &mut c.replace, &items)
            });
            ui.add_space(4.0);
            plot = self.probe_ui(ui, doc);
            ui.separator();
            let same = self.applied == Some(self.clean);
            // Feste Höhe, damit das Fenster beim Rechnen nicht springt
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 44.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_min_size(vec2(ui.available_width(), 44.0));
                let running = self.reading().filter(|_| self.applied.is_some());
                if let Some(b) = &running {
                    kit::row(ui, |ui| {
                        ui.add(egui::Spinner::new().size(14.0));
                        ui.label(RichText::new(&b.title).font(kit::bold(13.0)));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(format!("{:.0} %", b.part.unwrap_or(0.0) * 100.0)).font(kit::bold(13.0)));
                            ui.label(RichText::new(b.text()).weak());
                        });
                    });
                    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
                    kit::gauge(ui, bar, b.part);
                } else if self.applied.is_some() && self.stopped() {
                    kit::warn(ui, "Abgebrochen. Das Bild ist nicht vollständig. „Anwenden“ beginnt von vorn.");
                } else if let (Some(o), true) = (self.overview.as_ref().filter(|o| o.spec.clean.is_some()), self.applied.is_some()) {
                    let all = (o.profiles(o.full()) * o.spec.cols.len() as u64).max(1);
                    let share = super::fmt_num(o.removed as f64 * 100.0 / all as f64, 0..=3);
                    let n = super::app::thousands;
                    ui.label(format!("Angewendet: {} von {} Werten entfernt ({share} %)", n(o.removed), n(all)));
                    if !same {
                        ui.colored_label(ui.visuals().warn_fg_color, "Die geänderten Einstellungen gelten erst nach „Anwenden“.");
                    }
                } else {
                    ui.label("Noch nicht angewendet. Heatmap und 3D zeigen alle Werte der Datei.");
                    ui.label(RichText::new("Die Datei selbst bleibt in jedem Fall unverändert.").weak());
                }
            });
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 28.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if kit::primary(ui, "Anwenden", !same || self.stopped()) {
                    self.apply_clean();
                }
                let button = |t: &str, w: f32| egui::Button::new(t).min_size(vec2(w, 26.0));
                // Ohne offene Änderung gibt es nichts abzubrechen.
                let (t, hint) = if same { ("Schließen", "") } else { ("Abbrechen", "Schließt das Fenster und verwirft die Änderungen darin") };
                let r = ui.add(button(t, 96.0));
                close |= if hint.is_empty() { r.clicked() } else { r.on_hover_text(hint).clicked() };
                if self.applied.is_some() {
                    let hint = "Bricht eine laufende Berechnung ab und zeigt wieder alle Werte der Datei";
                    if ui.add(button("Nicht anwenden", 120.0)).on_hover_text(hint).clicked() {
                        self.applied = None;
                        close = true;
                    }
                }
            });
            if let Some(b) = plot {
                kit::stretched(ui, "ausreisser", b);
            }
        });
        self.clean_open = open && !close;
        if !self.clean_open {
            // Was nicht angewendet wurde, gilt beim nächsten Öffnen nicht mehr.
            let before = self.clean_before.take();
            self.clean = self.applied.or(before).unwrap_or(self.clean);
        }
    }

    /// Ein Profil vor und nach der Bereinigung
    fn probe_ui(&mut self, ui: &mut Ui, doc: &Document) -> Option<f32> {
        let data = self.data(doc);
        let n = data.n_data_rows();
        if self.spec.cols.len() < 3 || n == 0 {
            kit::note(ui, "Mit einer einzelnen Z-Spalte werden die Werte in der Reihenfolge der Datei geprüft. Eine Vorschau gibt es dann nicht.");
            return None;
        }
        self.probe = self.probe.min(n - 1);
        kit::row(ui, |ui| {
            ui.label("Vorschau an Profil");
            let mut k = self.probe + 1;
            if ui.add_sized(vec2(90.0, kit::ROW - 2.0), super::num(&mut k).range(1..=n)).changed() {
                self.probe = k - 1;
            }
            let hint = "Springt zu dem Wert, der in der ganzen Datei am stärksten von seinen Nachbarn abweicht.";
            match self.seek.as_ref().map(Job::poll) {
                Some(Poll::Pending) => {
                    ui.add(egui::Spinner::new().size(14.0));
                    ui.label("wird gesucht …");
                    return;
                }
                Some(Poll::Ready(hit)) => {
                    self.seek = None;
                    if let Some((row, _)) = hit {
                        self.probe = row.saturating_sub(data.fmt.data_start).min(n - 1);
                    }
                }
                Some(Poll::Failed) => self.seek = None,
                None => {}
            }
            if ui.add_enabled(self.complete, egui::Button::new("Stärkste Abweichung suchen")).on_hover_text(hint).clicked() {
                if let Some(o) = self.overview.clone() {
                    let v = data.clone();
                    self.seek = Some(Job::spawn("Stärkste Abweichung suchen", move |_| o.strongest(&v)));
                }
            }
        });
        type Key = (u64, u64, Clean, (f32, f32), Range<usize>);
        type Probe = Arc<(Vec<f32>, Vec<f32>, usize)>;
        let spec = GridSpec { clean: None, ..self.spec.clone() };
        let key: Key = (doc.stamp, data.fmt.data_start + self.probe, self.clean, spec.valid, spec.cols.clone());
        let id = egui::Id::unique("ausreisservorschau");
        let cached = ui.data(|d| d.get_temp::<(Key, Probe)>(id)).filter(|c| c.0 == key);
        let probe = cached.map(|c| c.1).unwrap_or_else(|| {
            let mut raw = vec![f32::NAN; spec.cols.len()];
            data.for_rows(key.1..key.1 + 1, |r, src, line| {
                grid::read_row(&data, &spec, r, src, line, &mut raw, &mut Work::default());
            });
            let mut z = raw.clone();
            let cut = self.clean.apply(&mut z, &mut Work::default());
            let p: Probe = Arc::new((raw, z, cut));
            ui.data_mut(|d| d.insert_temp(id, (key, p.clone())));
            p
        });
        let (raw, z, cut) = &*probe;
        let at = |i: usize, v: f32| [i as f64 + 1.0, v as f64];
        let line = |v: &[f32]| -> Vec<[f64; 2]> { v.iter().enumerate().map(|(i, v)| at(i, *v)).collect() };
        let gone: Vec<[f64; 2]> = raw.iter().zip(z).enumerate().filter(|(_, (a, b))| a.is_finite() && a != b).map(|(i, (a, _))| at(i, *a)).collect();
        let dark = ui.visuals().dark_mode;
        let (before, after) = (ui.visuals().weak_text_color(), super::colors::series(0, dark));
        let red = ui.visuals().error_fg_color;
        let h = kit::stretch(ui, "ausreisser", 190.0);
        let plot = Plot::new(("vorschau", doc.id, self.probe))
            .height(h)
            .width(ui.available_width())
            .grid_color(super::chart::grid_color(dark))
            .allow_scroll(false)
            .y_axis_min_width(48.0)
            .x_axis_formatter(|m, _| num(m.value))
            .y_axis_formatter(|m, _| num(m.value))
            .show(ui, |p| {
                p.line(Line::new("Original", PlotPoints::new(line(raw))).color(before).width(1.0));
                p.line(Line::new("Bereinigt", PlotPoints::new(line(z))).color(after).width(1.8));
                p.points(egui_plot::Points::new("Entfernt", PlotPoints::new(gone)).color(red).radius(4.0).filled(false));
            });
        kit::row(ui, |ui| {
            for (c, n) in [(before, "Original"), (after, "Bereinigt"), (red, "Entfernt")] {
                kit::swatch(ui, c);
                ui.label(n);
                ui.add_space(8.0);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(format!("{cut} Werte in diesem Profil")));
        });
        Some(plot.response.rect.bottom())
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
        let whole = ui.available_rect_before_wrap();
        let room = egui::Rect::from_min_max(whole.min, pos2(whole.max.x - SCALE_W, whole.max.y));
        let outer = ui;
        let ui = &mut outer.new_child(egui::UiBuilder::new().max_rect(room));
        let full = o.full();
        let [ax, ay] = self.axes(&o.layout);
        let (kx, ky) = (ax.kind, ay.kind);
        let mut plot = Plot::new(("heatmap", doc.id))
            .allow_double_click_reset(false)
            .x_axis_label(ax.name.clone())
            .y_axis_label(ay.name.clone())
            .x_axis_formatter(move |m, r| super::fmt_mark(m, r, kx, num))
            .y_axis_formatter(move |m, r| super::fmt_mark(m, r, ky, num))
            .y_axis_min_width(56.0)
            .allow_drag(!self.measuring())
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
        if out.response.double_clicked() && !self.measuring() {
            self.reset_view = true;
        }
        let t = out.transform;
        self.update_gauge(ui.ctx(), doc, &o);
        if self.measuring() {
            self.gauge_ui(ui, &out.response, &t, [&ax, &ay]);
        }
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
                if self.plane_job.is_none() {
                    self.heat.request(ui.ctx(), want, &o, &data, self.complete);
                }
            }
        }
        let pointer = out.response.hover_pos().map(|p| t.value_from_position(p));
        if let Some(v) = pointer {
            let (x, y) = (ax.unit(v.x), ay.unit(v.y));
            if x >= 0.0 && y >= 0.0 && x < full.x1 && y < full.y1 {
                if out.response.clicked() && !self.measuring() {
                    self.cursor = Some([x, y]);
                }
                let z = shown.as_ref().and_then(|r| lookup(r, x, y));
                let z = z.map_or("ungültig".to_owned(), |z| num(z as f64));
                let s = {
                    let c = o.spec.cols.start;
                    format!("{}   {}   Z {z} {}", ax.cell(x, doc, c), ay.cell(y, doc, c), self.z_unit)
                };
                let pos = frame.left_top() + vec2(10.0, 10.0);
                let g = ui.painter().layout_no_wrap(s, FontId::proportional(13.0), ui.visuals().text_color());
                ui.painter().rect_filled(egui::Rect::from_min_size(pos, g.size()).expand(5.0), 4.0, ui.visuals().panel_fill.gamma_multiply(0.9));
                ui.painter().galley(pos, g, Color32::WHITE);
            }
        }
        self.scale(outer, frame.y_range(), room.max.x);
    }

    /// Farbleiste mit Teilung rechts neben dem Bild
    fn scale(&self, ui: &Ui, y: egui::Rangef, x: f32) {
        let bar = egui::Rect::from_x_y_ranges(x + 10.0..=x + 24.0, y);
        let (p, lut, lim) = (ui.painter(), self.lut(), self.limits());
        let n = 128;
        for i in 0..n {
            let h = bar.height() / n as f32;
            let top = bar.max.y - (i + 1) as f32 * h;
            p.rect_filled(egui::Rect::from_min_size(pos2(bar.min.x, top), vec2(bar.width(), h + 0.6)), 0.0, lut[i * 255 / (n - 1)]);
        }
        let ink = ui.visuals().text_color();
        p.rect_stroke(bar, 0.0, Stroke::new(1.0, ink.gamma_multiply(0.5)), egui::StrokeKind::Outside);
        if !self.z_unit.is_empty() {
            p.text(pos2(bar.min.x, bar.max.y + 11.0), Align2::LEFT_CENTER, format!("[{}]", self.z_unit), FontId::proportional(11.5), ink);
        }
        for v in ticks(lim.0 as f64, lim.1 as f64, (bar.height() as f64 / 45.0).clamp(2.0, 10.0), Kind::Number).0 {
            let t = ((v - lim.0 as f64) / (lim.1 - lim.0) as f64) as f32;
            let at = pos2(bar.max.x, bar.max.y - t.clamp(0.0, 1.0) * bar.height());
            p.hline(at.x..=at.x + 4.0, at.y, Stroke::new(1.0, ink.gamma_multiply(0.6)));
            p.text(at + vec2(7.0, 0.0), Align2::LEFT_CENTER, num(v), FontId::proportional(11.5), ink);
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
    fn sections(&mut self, ui: &mut Ui, doc: &Document, o: &Arc<Overview>) {
        let Some([x, y]) = self.cursor else { return };
        let (col, row) = (x.floor(), y.floor());
        let axes = self.axes(&o.layout);
        let key: CutKey = (col as u64, row as u64, self.generation, self.level as u8, self.agg as u8, self.steps.clone());
        match self.cut_job.as_ref().map(|(_, j)| j.poll()) {
            Some(Poll::Ready(c)) => self.cut = self.cut_job.take().map(|j| (j.0, Arc::new(c))),
            Some(Poll::Failed) => self.cut = self.cut_job.take().map(|j| (j.0, Arc::default())),
            Some(Poll::Pending) => ui.ctx().request_repaint_after(Duration::from_millis(10)),
            None => {}
        }
        if self.cut_job.is_none() && self.plane_job.is_none() && self.cut.as_ref().is_none_or(|c| c.0 != key) {
            let cuts = Cuts { axes: axes.clone(), o: o.clone(), data: self.data(doc), shot: self.shot(o.full(), 1, 1) };
            self.cut_job = Some((key, Job::spawn("Schnitte", move |p| cuts.at(x, y, p))));
            ui.ctx().request_repaint_after(Duration::from_millis(10));
        }
        let cut = self.cut.as_ref().map(|c| c.1.clone()).unwrap_or_default();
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
                    .x_axis_formatter(move |m, r| super::fmt_mark(m, r, kind, num))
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

    fn hide_dropouts(&mut self, valid: (f32, f32)) {
        self.valid = (valid.0.max(-OPEN), valid.1.min(OPEN));
        self.use_valid = true;
    }

    /// Für automatische Aufnahmen: Aussetzer ausblenden, sobald sie erkannt sind.
    pub fn demo(&mut self, mode: &str, frame: u32) {
        match (mode, frame) {
            ("ausreisser", 40) => (self.clean_open, self.applied) = (true, Some(self.clean)),
            ("glatt", 40) => self.steps = Arc::new(vec![Smooth::ALL[1].1, Smooth::ALL[5].1]),
            ("3d-alle", 40) => self.load_all(true),
            ("heatmap-messen" | "3d-messen", 40) => {
                self.gauge = Some(Default::default());
                let (x, y) = (self.region.x1, self.region.y1);
                self.add_area([x * 0.2, y * 0.3], [x * 0.5, y * 0.6], false);
                self.add_area([x * 0.7, y * 0.5], [x * 0.7, y * 0.5], true);
            }
            _ => {}
        }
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
        let space = ui.available_size();
        let (rect, resp) = ui.allocate_exact_size(vec2((space.x - SCALE_W).max(50.0), space.y), Sense::click_and_drag());
        let h = (rect.height() * 0.6).min(360.0);
        self.scale(ui, egui::Rangef::new(rect.center().y - h / 2.0, rect.center().y + h / 2.0), rect.max.x);
        if gpu.as_ref().is_none_or(|g| g.0 != doc.id) {
            let r = gpu.take().map_or_else(|| Renderer::new(rs), |g| g.1);
            *gpu = Some((doc.id, r));
            self.mesh_version = 0;
        }
        let renderer = &mut gpu.as_mut().unwrap().1;

        let near = (Camera::default().dist / self.camera.dist).clamp(1.0, 8.0).log2().floor().exp2() as usize;
        let (max, most) = renderer.limits();
        let side = if self.all { max } else { (self.quality * near).min(max) };
        let cells = MAX_MESH.min(most);
        let r = self.region;
        let fit = |span: f64| (span.ceil() as usize).clamp(2, side);
        let (mut w, mut h) = (fit(r.x1 - r.x0), fit(r.y1 - r.y0));
        if w * h > cells {
            // Die Punkte des Profils behalten, Profile zusammenfassen.
            let (long, short) = if o.layout.flipped() { (&mut w, &mut h) } else { (&mut h, &mut w) };
            *short = (*short).min(cells / 2);
            *long = (cells / *short).max(2);
        }
        let want = self.want(r, w, h);
        let data = self.data(doc);
        if self.plane_job.is_none() {
            self.solid.request(ui.ctx(), want, &o, &data, self.complete);
        }
        let mut building = renderer.poll();
        if self.solid.version != self.mesh_version && !building {
            if let Some(r) = &self.solid.raster {
                renderer.set_data(r.clone());
                self.mesh_version = self.solid.version;
                building = true;
            }
        }
        self.meshing = building.then(|| self.meshing.unwrap_or_else(Instant::now));
        if building {
            ui.ctx().request_repaint_after(Duration::from_millis(10));
        }
        let Some(shown) = renderer.shown() else { return };

        // Längere Seite = 2 Einheiten; sehr lange Scans werden auf 1:2 gestaucht.
        let lim = self.limits();
        let [ax, ay] = self.axes(&o.layout);
        let (lx, ly) = ((shown.x1 - shown.x0) * ax.step, (shown.y1 - shown.y0) * ay.step);
        let unit = 2.0 / lx.max(ly);
        let squeeze = |v: f64| if self.true_scale { (v * unit) as f32 } else { (v * unit).max(1.0) as f32 };
        let sz = if self.true_scale { ((lim.1 - lim.0) as f64 * unit) as f32 } else { self.height * 2.0 };
        let size = [squeeze(lx), squeeze(ly), sz.max(1e-5)];
        let look = Look { size, range: lim, shade: if self.shade { 1.0 } else { 0.0 } };
        let aspect = rect.width() / rect.height().max(1.0);

        // Kamera
        let c = &mut self.camera;
        let d = resp.drag_delta();
        if resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) {
            // Drehpunkt ist die Stelle der Fläche unter dem Zeiger.
            let hit = ui.input(|i| i.pointer.interact_pos()).zip(self.solid.raster.as_ref().filter(|r| r.rect == shown)).and_then(|(p, r)| {
                let p = (p - rect.center()) / (rect.size() / 2.0);
                c.pick([p.x, -p.y], aspect, r, &look)
            });
            if let Some(p) = hit {
                c.focus(p);
                let at = |v: f32, size: f32, a: f64, b: f64| a + (b - a) * (v / size + 0.5) as f64;
                self.spot = Some([at(p.x, size[0], shown.x0, shown.x1), at(p.y, size[1], shown.y0, shown.y1)]);
            }
            self.pivot = hit;
            self.touched = hit.is_some();
        }
        if resp.dragged_by(PointerButton::Primary) && !ui.input(|i| i.modifiers.shift) {
            c.turn(self.pivot.unwrap_or(c.target), -d.x * 0.008, d.y * 0.008);
        } else if resp.dragged() {
            let [right, up, _] = c.axes();
            let k = c.dist * 0.73 / rect.height();
            c.target = c.target + right * (-d.x * k) + up * (d.y * k);
        }
        if resp.hovered() {
            let (s, z) = ui.input(|i| (i.smooth_scroll_delta().y, i.zoom_delta()));
            c.dist = (c.dist * (-s * 0.002).exp() / z).clamp(0.05, 20.0);
        }
        if resp.double_clicked() && self.gauge.is_none() {
            *c = Camera::default();
        }
        if let (true, Some(p)) = (resp.clicked() && self.touched, self.spot) {
            self.add_area(p, p, true);
        }
        self.update_gauge(ui.ctx(), doc, &o);
        if !resp.is_pointer_button_down_on() {
            self.pivot = None;
        }

        let cam = self.camera;
        let m = cam.matrix(aspect);
        let scale = ui.ctx().pixels_per_point();
        let px = [(rect.width() * scale) as u32, (rect.height() * scale) as u32];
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
        if let Some(p) = self.pivot.and_then(|p| project(&m, p)) {
            let p = rect.center() + vec2(p[0] * rect.width() / 2.0, -p[1] * rect.height() / 2.0);
            painter.circle(p, 5.0, Color32::WHITE, Stroke::new(2.0, kit::of(ui).accent));
        }
        self.gauge_marks(ui, &painter, |x, y, z| {
            let part = |v: f64, a: f64, b: f64| ((v - a) / (b - a) * 2.0 - 1.0) as f32;
            let (x, y) = (part(x, shown.x0, shown.x1), part(y, shown.y0, shown.y1));
            if x.abs() > 1.0 || y.abs() > 1.0 { None } else { at(x, y, part(z, lim.0 as f64, lim.1 as f64).clamp(-1.0, 1.0)) }
        });
        let font = FontId::proportional(12.0);
        let ink = ui.visuals().text_color();
        let mid = at(0.0, 0.0, floor).unwrap_or(rect.center());
        let label = |p: Option<egui::Pos2>, out: f32, s: String, strong: bool| {
            let Some(p) = p else { return };
            let dir = (p - mid).normalized() * out;
            painter.text(p + dir, Align2::CENTER_CENTER, s, font.clone(), if strong { ink } else { ink.gamma_multiply(0.75) });
        };
        let foot = corner.and_then(|(_, x, y)| at(x, y, floor));
        let free = |p: Option<egui::Pos2>| p.filter(|p| foot.is_none_or(|f| (*p - f).length() > 26.0));
        let flat = cam.pitch.abs() < 0.08;
        if !(flat && b.x.abs() > 0.95) {
            let (a, e) = (ax.value(shown.x0), ax.value(shown.x1));
            let (marks, res) = ticks(a, e, 5.0, ax.kind);
            for v in marks {
                let x = ((v - a) / (e - a) * 2.0 - 1.0) as f32;
                seg(at(x, fy, floor), at(x, fy * 1.02, floor));
                label(free(at(x, fy, floor)), if ax.kind.is_time() { 48.0 } else { 18.0 }, ax.text(v, res), false);
            }
            label(at(0.0, fy, floor), if ax.kind.is_time() { 100.0 } else { 52.0 }, ax.name.clone(), true);
        }
        if !(flat && b.y.abs() > 0.95) {
            let (a, e) = (ay.value(shown.y0), ay.value(shown.y1));
            let (marks, res) = ticks(a, e, 5.0, ay.kind);
            for v in marks {
                let y = ((v - a) / (e - a) * 2.0 - 1.0) as f32;
                label(free(at(fx, y, floor)), if ay.kind.is_time() { 48.0 } else { 30.0 }, ay.text(v, res), false);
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
    }
}

/// Alles, was ein Schnitt zum Rechnen braucht
struct Cuts {
    axes: [AxisView; 2],
    o: Arc<Overview>,
    data: View,
    shot: Shot,
}

impl Cuts {
    /// Werte entlang X (bei festem Y) und entlang Y (bei festem X).
    fn at(&self, x: f64, y: f64, progress: &Progress) -> Cut {
        let (axes, o, data) = (&self.axes, &self.o, &self.data);
        let (full, p, l) = (o.full(), self.shot.plane, &o.layout);
        // Über viele Zeilen aus der Übersicht, ein einzelnes Profil aus der Datei
        let cut = |k: usize, file: Option<&View>| -> Option<Vec<[f64; 2]>> {
            let (len, n) = (l.size[k], (l.size[k] as usize).clamp(1, if file.is_some() { 8192 } else { 3000 }));
            let shot = if k == 0 {
                Shot { rect: Rect { y0: y.floor(), y1: y.floor() + 1.0, ..full }, w: n, h: 1, ..self.shot.clone() }
            } else {
                Shot { rect: Rect { x0: x.floor(), x1: x.floor() + 1.0, ..full }, w: 1, h: n, ..self.shot.clone() }
            };
            let t = o.shot(&shot, file, progress)?;
            let m = if k == 0 { t.w } else { t.h };
            let at = |i: usize| axes[k].value((i as f64 + 0.5) / m as f64 * len);
            Some((0..m).map(|i| (at(i), t.vals[if k == 0 { i } else { i * t.w }])).filter(|p| p.1.is_finite()).map(|p| [p.0, p.1 as f64]).collect())
        };
        let sampled = |k: usize| cut(k, None).unwrap_or_default();
        // Ein einzelnes Profil kommt unverdichtet aus der Datei.
        let profile = |at: f64| -> Option<Vec<[f64; 2]>> {
            if !self.shot.steps.is_empty() {
                // Filter brauchen die Nachbarprofile; sehr große Fenster rechnen mit der Übersicht.
                let k = l.flipped() as usize;
                let far = crate::core::clean::reach(&self.shot.steps)[1 - k] > 300.0;
                return if far { None } else { cut(k, Some(data)) };
            }
            let r = data.fmt.data_start + l.file_row(at)?;
            let mut z = vec![f32::NAN; o.spec.cols.len()];
            data.for_rows(r..r + 1, |r, src, line| {
                grid::read_row(data, &o.spec, r, src, line, &mut z, &mut Work::default());
            });
            let k = if l.flipped() { 1 } else { 0 };
            let point = |i: usize, v: f32| {
                let i = i as f64 + 0.5;
                let (px, py) = if k == 0 { (i, y.floor() + 0.5) } else { (x.floor() + 0.5, i) };
                [axes[k].value(i), v as f64 - p[0] - p[1] * px - p[2] * py]
            };
            Some(z.iter().enumerate().filter(|(_, v)| v.is_finite()).map(|(i, v)| point(i, *v)).collect())
        };
        if l.flipped() { (sampled(0), profile(x).unwrap_or_else(|| sampled(1))) } else { (profile(y).unwrap_or_else(|| sampled(0)), sampled(1)) }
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

const PEAK_HINT: &str = "Zeigt je Punkt den Wert, der am weitesten vom Mittelwert entfernt liegt, egal ob nach oben oder unten.";
const ALL_HINT: &str = "Holt jedes Profil in die Ansicht. Passen nicht alle einzeln ins Bild, zeigt jede Zeile den Wert mit der größten \
     Abweichung statt des Mittelwerts. So geht kein Ausreißer unter.";

/// Eine Richtung der Daten: Profile oder Spalten
struct Dim {
    all: u64,
    /// Im Ausschnitt
    seen: u64,
    /// Davon in die Darstellung eingerechnet
    read: u64,
    /// Zeilen oder Spalten der Darstellung
    lines: u64,
}

impl Dim {
    fn per(&self) -> f64 {
        (self.read as f64 / self.lines.max(1) as f64).max(1.0)
    }

    fn merged(&self) -> bool {
        self.per() > 1.001
    }
}

fn per_text(v: f64) -> String {
    if v < 10.0 { super::fmt_num(v, 0..=1) } else { super::app::thousands(v.round() as u64) }
}

/// Was von den Daten im Ausschnitt zu sehen ist
struct Cover {
    rows: Dim,
    /// Profile ohne gültigen Achsenwert; sie haben keinen Platz im Bild.
    lost: u64,
    /// Bei Einzelpunkten gibt es keine festen Spalten.
    cols: Option<Dim>,
    loading: bool,
    word: &'static str,
    line: &'static str,
    range: Option<(f32, f32)>,
}

/// Auswahl einer Glättung oder eines Filters
fn smooth_menu(ui: &mut Ui, smoothers: bool) -> Option<Smooth> {
    let n = Smooth::SMOOTHERS;
    let list = if smoothers { &Smooth::ALL[..n] } else { &Smooth::ALL[n..] };
    let mut pick = None;
    for (name, s, hint) in list {
        if ui.button(*name).on_hover_text(*hint).clicked() {
            pick = Some(*s);
        }
    }
    pick
}
