//! Linien-, Punkt-, Balkendiagramme und Histogramme über mehrere Dateien.

use super::{colors, icons, kit};
use crate::core::calc::Names;
use crate::core::detect::Kind;
use crate::core::doc::Document;
use crate::core::job::{Job, Poll};
use crate::core::view::{Axis, ColSrc};
use crate::dsp::{self, Area, Step, ZeroRef};
use eframe::egui::{self, Color32, DragValue, Id, Key, Rect, RichText, Ui, vec2};
use egui_plot::{Bar, BarChart, CoordinatesFormatter, Corner, GridMark, Legend, Line, Plot, PlotBounds, PlotPoints, Points};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

mod axes;
mod bestfit;
mod mark;
mod snap;
mod spectrum;
mod zero;
pub use axes::{OwnY, Place};
pub use mark::{Erase, MeasureOpts, Tool};
pub use snap::SnapOpts;
use zero::{Picker, Picking, for_others};

type Col = Arc<Vec<f64>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Form {
    Line,
    Scatter,
    Bar,
    Histogram,
    /// Amplitude über der Frequenz
    Spectrum,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lock {
    Free,
    X,
    Y,
}

/// Aufteilung auf mehrere Diagramme
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stack {
    Together,
    Unit,
    Column,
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
        Self { sorted: x.windows(2).all(|w| w[0] <= w[1]), ext: Extremes { lo, hi }, bounds: (b[0] <= b[1]).then_some(b), x, y }
    }

    /// Zahl der Messpunkte mit X zwischen `a` und `b`
    fn within(&self, a: f64, b: f64) -> u64 {
        if self.sorted {
            return (self.x.partition_point(|x| *x <= b).saturating_sub(self.x.partition_point(|x| *x < a))) as u64;
        }
        self.x.iter().filter(|x| **x >= a && **x <= b).count() as u64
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
                best =
                    Some(best.map_or((l, h), |(bl, bh)| (if self.y[l] < self.y[bl] { l } else { bl }, if self.y[h] > self.y[bh] { h } else { bh })));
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

type GeoKey = (usize, [u64; 4], [u64; 4], u32, u32, Form);
/// Kurve nach der Vorverarbeitung, dieselbe mit Faktor und Neigung, X ihres Nullabgleichs und ein Fehler
type Processed = (Arc<Curve>, Arc<Curve>, Option<f64>, Option<String>);

pub struct Series {
    id: u64,
    pub doc: u64,
    col: ColSrc,
    /// Eindeutiger Spaltenname; verbindet gleiche Spalten verschiedener Dateien
    key: String,
    x: Axis,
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
    /// Abbildung der Werte ins Diagramm in X und Y: Verschiebung und eigene Achse
    map: [Place; 2],
    /// Aus dem Best-Fit: Faktor auf die Werte und Neigung je X-Einheit ab dem ersten X
    pub factor: f64,
    pub tilt: f64,
    raw: Option<(Col, Col)>,
    raw_rev: u64,
    curve: Option<Arc<Curve>>,
    /// Wie `curve`, aber ohne Faktor und Neigung
    plain: Option<Arc<Curve>>,
    pub error: Option<String>,
    job: Option<Job<Processed>>,
    spec: Option<Option<Arc<Curve>>>,
    spec_info: Option<Result<dsp::Spectrum, String>>,
    spec_job: Option<Job<(Option<Curve>, Result<dsp::Spectrum, String>)>>,
    /// Einstellungen des fertigen oder laufenden Spektrums
    spec_for: dsp::SpecOpts,
    stale: bool,
    /// Nur die Schritte davor rechnen: Für diesen Nullabgleich wird gerade ausgewählt.
    hold: Option<usize>,
    /// Nur Faktor oder Neigung haben sich geändert.
    bent: bool,
    /// Wo in X die Werte des letzten Nullabgleichs liegen
    zero_at: Option<f64>,
    /// Nullabgleich, nach dem sich die Höhe im Diagramm schon richtet
    zeroed: Option<ZeroRef>,
    /// Was der angewendete Best-Fit an der Lage geändert hat
    fitted: Option<bestfit::Fitted>,
    /// Die Werte sind neu, die Ansicht muss vielleicht nachrücken.
    fresh: bool,
    geo: Option<(GeoKey, Arc<Vec<Vec<[f64; 2]>>>)>,
}

struct Load {
    doc: u64,
    rev: u64,
    cols: Vec<Axis>,
    job: Job<Option<Vec<Col>>>,
}

struct Known {
    stamp: (u64, usize),
    header: bool,
    names: Names,
    /// Dateien mit gleichem Kopf haben dieselbe Gruppe.
    group: u64,
}

/// Gleicher Kopf: mindestens 80 % der Spalten der schmaleren Datei kommen in der anderen vor.
fn same_header(a: &Known, b: &Known) -> bool {
    let (a, b) = if a.names.keys.len() <= b.names.keys.len() { (a, b) } else { (b, a) };
    if !a.header || !b.header {
        return a.header == b.header && a.names.keys.len() == b.names.keys.len();
    }
    let hits = a.names.keys.iter().filter(|k| b.names.find(k).is_some()).count();
    hits > 0 && hits * 5 >= a.names.keys.len() * 4
}

pub struct Chart {
    pub series: Vec<Series>,
    pub form: Form,
    selected: Option<u64>,
    /// Kurven statt Ansicht ziehen
    moving: bool,
    lock: Lock,
    grabbed: Option<u64>,
    pub snap: SnapOpts,
    /// Gegriffener Messpunkt ohne Verschiebung
    pin: Option<[f64; 2]>,
    best: Option<bestfit::BestFit>,
    picking: Option<Picking>,
    /// Markierte Messwerte, zum Messen oder Löschen
    marks: Option<mark::Marks>,
    pub measure: MeasureOpts,
    pub spec: dsp::SpecOpts,
    /// Auftrag an die Anwendung aus dem Werkzeug „Punkte löschen“
    pub wish: Option<Erase>,
    /// Das letzte Löschen lässt sich noch zurücknehmen.
    pub restorable: bool,
    /// Dateinamen nach Nummer
    files: HashMap<u64, String>,
    axes: axes::Axes,
    /// Höhe anpassen, sobald alle Kurven fertig sind
    refit_y: bool,
    /// Kurven haben sich bewegt: einpassen, aber nicht, wenn jemand einen Ausschnitt gewählt hat.
    adapt: bool,
    /// Eben hinzugefügte Kurven, die zu sehen sein sollen
    added: Vec<u64>,
    /// Ein selbst gewählter Ausschnitt ist zu sehen.
    zoomed: bool,
    /// Zuletzt sichtbarer Bereich je Diagramm
    seen: HashMap<String, [f64; 4]>,
    pub(super) fit_opts: crate::fit::Options,
    /// Nach einem Abbruch startet nichts von selbst neu.
    paused: bool,
    /// Verschiebung laut Maus, ohne Einrasten
    free: [f64; 2],
    stack: Option<Stack>,
    markers: bool,
    bins: usize,
    /// Dateien mit derselben Nummer teilen sich Auswahl, X-Achse und Vorverarbeitung.
    team: HashMap<u64, u64>,
    hidden: HashSet<u64>,
    /// Gewählte Datei; ihre gemeinsamen Dateien bestimmen, was gemessen wird.
    current: u64,
    doc_slots: HashMap<u64, usize>,
    names: HashMap<u64, Known>,
    /// Ausschnitt mit der linken Maustaste aufziehen
    box_zoom: bool,
    zoom: f32,
    fit_y: bool,
    /// Sichtbarer Bereich des ersten Diagramms
    last_bounds: [f64; 4],
    pub default_x: HashMap<u64, Axis>,
    loads: Vec<Load>,
    fit: bool,
    next_id: u64,
    /// Messpunkte insgesamt, im Ausschnitt und gezeichnet
    counts: [u64; 3],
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
            snap: SnapOpts::default(),
            pin: None,
            best: None,
            picking: None,
            marks: None,
            measure: MeasureOpts::default(),
            spec: Default::default(),
            wish: None,
            restorable: false,
            files: HashMap::new(),
            axes: Default::default(),
            refit_y: false,
            adapt: false,
            added: vec![],
            zoomed: false,
            seen: HashMap::new(),
            fit_opts: Default::default(),
            paused: false,
            free: [0.0; 2],
            stack: None,
            markers: false,
            bins: 80,
            team: HashMap::new(),
            hidden: HashSet::new(),
            current: 0,
            doc_slots: HashMap::new(),
            names: HashMap::new(),
            box_zoom: false,
            zoom: 1.0,
            fit_y: false,
            last_bounds: [0.0; 4],
            default_x: HashMap::new(),
            loads: vec![],
            fit: true,
            next_id: 1,
            counts: [0; 3],
            area: Rect::NOTHING,
        }
    }
}

/// Was die Anwendung nach dem Zeichnen erledigen soll.
/// Sichtbare Kurve mit verarbeiteten Werten, für Auswertungen
pub struct Sample {
    pub id: u64,
    pub doc: u64,
    pub col: ColSrc,
    pub name: String,
    pub file: String,
    /// Beschriftung mit Einheit
    pub x_name: String,
    pub y_name: String,
    pub x_kind: Kind,
    pub x: Col,
    pub y: Col,
    pub sorted: bool,
    pub dx: f64,
    pub dy: f64,
    /// Die Werte stehen genau so in der Datei.
    pub plain: bool,
}

pub enum Request {
    /// Verarbeitete Kurve als neue Spalte in ihre Datei übernehmen
    AddColumn { doc: u64, name: String, unit: String, vals: Vec<f64>, note: String },
}

pub(super) fn fmt_num(v: f64) -> String {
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

impl Chart {
    pub fn has(&self, doc: u64, col: ColSrc) -> bool {
        self.series.iter().any(|s| s.doc == doc && s.col == col)
    }

    /// Liest die Spaltennamen neuer und geänderter Dateien und bildet Gruppen mit gleichem Kopf.
    pub fn refresh(&mut self, docs: &[&Document]) {
        let mut changed = self.names.len();
        self.names.retain(|id, _| docs.iter().any(|d| d.id == *id));
        changed -= self.names.len();
        for d in docs.iter().filter(|d| d.ready()) {
            let stamp = (d.stamp, d.view.n_cols());
            if self.names.get(&d.id).is_none_or(|k| k.stamp != stamp) {
                let k = Known { stamp, header: d.view.fmt.header_row.is_some(), names: Names::new(&d.view), group: d.id };
                self.names.insert(d.id, k);
                changed += 1;
            }
        }
        if changed == 0 {
            return;
        }
        let ids: Vec<u64> = docs.iter().map(|d| d.id).filter(|id| self.names.contains_key(id)).collect();
        for (i, id) in ids.iter().enumerate() {
            let me = &self.names[id];
            let first = ids[..i].iter().find(|o| same_header(&self.names[o], me));
            let g = first.map_or(*id, |o| self.names[o].group);
            self.names.get_mut(id).unwrap().group = g;
        }
        for s in &mut self.series {
            if let Some((k, c)) = self.names.get(&s.doc).and_then(|k| Some((k, k.names.pos(s.col)?))) {
                s.key = k.names.keys[c].clone();
            }
        }
    }

    /// Alle offenen Dateien mit gleichem Kopf, einschließlich `doc`.
    pub fn peers(&self, doc: u64) -> Vec<u64> {
        let Some(g) = self.names.get(&doc).map(|k| k.group) else { return vec![doc] };
        let mut v: Vec<u64> = self.names.iter().filter(|(_, k)| k.group == g).map(|(id, _)| *id).collect();
        v.sort();
        v
    }

    /// Dateien, für die Änderungen an `doc` gelten, einschließlich `doc`.
    pub fn targets(&self, doc: u64) -> Vec<u64> {
        let Some(t) = self.team.get(&doc) else { return vec![doc] };
        let mut v: Vec<u64> = self.team.iter().filter(|(id, k)| *k == t && (**id == doc || self.names.contains_key(id))).map(|e| *e.0).collect();
        v.sort();
        v
    }

    /// Nimmt `id` zu den Dateien hinzu, für die Änderungen an `from` gelten, und gleicht sie an.
    pub fn join(&mut self, docs: &[&Document], from: u64, id: u64) {
        self.refresh(docs);
        let find = |id| docs.iter().copied().find(|d| d.id == id);
        let (Some(a), Some(b)) = (find(from), find(id)) else { return };
        if from == id || !self.names.contains_key(&from) || !self.names.contains_key(&id) {
            return;
        }
        let x = self.x_of(docs, a);
        let team = *self.team.entry(from).or_insert(self.next_id);
        self.next_id += 1;
        self.team.insert(id, team);
        if let Some(x) = self.map_axis(x, from, b) {
            self.put_x(b, x);
        }
        let mine: Vec<_> = self.series.iter().filter(|s| s.doc == from).map(|s| (s.key.clone(), for_others(&s.steps), s.rate)).collect();
        for (key, steps, rate) in mine {
            let Some(c) = self.names[&id].names.find(&key) else { continue };
            self.add(docs, b, c, &key);
            for s in self.series.iter_mut().filter(|s| s.doc == id && s.key == key && (s.steps != steps || s.rate != rate)) {
                s.steps = steps.clone();
                s.rate = rate;
                s.stale = true;
            }
        }
    }

    /// Löst eine Datei aus der gemeinsamen Auswahl. Ihre Kurven bleiben stehen.
    pub fn leave(&mut self, id: u64) {
        self.team.remove(&id);
    }

    /// Überträgt eine Achse nach Spaltennamen auf eine andere Datei.
    fn map_axis(&self, x: Axis, from: u64, to: &Document) -> Option<Axis> {
        if from == to.id {
            return Some(x);
        }
        let (a, b) = (&self.names.get(&from)?.names, &self.names.get(&to.id)?.names);
        x.map(|c| Some(to.view.col_src(b.find(&a.keys[a.pos(c)?])?)))
    }

    /// X-Achse einer Datei: gewählt, sonst wie in den anderen Dateien, sonst erraten.
    pub fn x_of(&mut self, docs: &[&Document], d: &Document) -> Axis {
        if let Some(x) = self.default_x.get(&d.id) {
            return *x;
        }
        self.refresh(docs);
        let like = self.targets(d.id).into_iter().find_map(|o| self.map_axis(*self.default_x.get(&o)?, o, d));
        let x = like.unwrap_or_else(|| Self::guess_x(d));
        self.default_x.insert(d.id, x);
        x
    }

    /// Zeichnet eine Spalte oder entfernt sie, je nach Schalter in allen Dateien mit gleichem Kopf.
    /// Liefert die Namen der Dateien, denen die Spalte fehlt.
    pub fn toggle(&mut self, docs: &[&Document], id: u64, col: usize) -> Vec<String> {
        self.refresh(docs);
        let Some(key) = self.names.get(&id).and_then(|k| k.names.keys.get(col)).cloned() else { return vec![] };
        let Some(me) = docs.iter().find(|d| d.id == id) else { return vec![] };
        let on = !self.has(id, me.view.col_src(col));
        let targets = self.targets(id);
        let mut missing = vec![];
        for d in docs.iter().filter(|d| targets.contains(&d.id)) {
            // Die angeklickte Spalte selbst gilt auch dann, wenn ihr Name mehrfach vorkommt.
            match if d.id == id { Some(col) } else { self.names[&d.id].names.find(&key) } {
                Some(c) if on => self.add(docs, d, c, &key),
                Some(c) => {
                    let src = d.view.col_src(c);
                    self.series.retain(|s| !(s.doc == d.id && s.col == src));
                }
                None => missing.push(d.name.clone()),
            }
        }
        if on {
            self.selected = self.series.iter().find(|s| s.doc == id && s.key == key).map(|s| s.id);
        }
        missing
    }

    fn add(&mut self, docs: &[&Document], doc: &Document, col: usize, key: &str) {
        let src = doc.view.col_src(col);
        if self.has(doc.id, src) {
            return;
        }
        let x = self.x_of(docs, doc);
        let peers = self.targets(doc.id);
        let like = self.series.iter().find(|s| s.key == key && peers.contains(&s.doc));
        let (steps, rate) = like.map_or((vec![], None), |s| (for_others(&s.steps), s.rate));
        if !self.doc_slots.contains_key(&doc.id) {
            let free = (0..).find(|k| !self.doc_slots.values().any(|s| s == k)).unwrap();
            self.doc_slots.insert(doc.id, free);
        }
        // Kleinste freie Farbe: bestehende Kurven behalten ihre.
        let slot = (0..).find(|k| !self.series.iter().any(|s| s.slot == *k)).unwrap();
        let mut s = Series {
            id: self.next_id,
            doc: doc.id,
            col: src,
            key: key.to_owned(),
            x,
            name: doc.view.col_name(col),
            unit: doc.view.col_unit(col),
            x_name: String::new(),
            x_kind: Kind::Number,
            slot,
            visible: true,
            steps,
            rate,
            auto_rate: None,
            dx: 0.0,
            dy: 0.0,
            map: [Place::ONE; 2],
            factor: 1.0,
            tilt: 0.0,
            raw: None,
            raw_rev: 0,
            curve: None,
            plain: None,
            error: None,
            job: None,
            spec: None,
            spec_info: None,
            spec_job: None,
            spec_for: Default::default(),
            stale: false,
            hold: None,
            bent: false,
            zero_at: None,
            zeroed: None,
            fitted: None,
            fresh: false,
            geo: None,
        };
        s.update_x(doc);
        self.paused = false;
        self.next_id += 1;
        self.added.push(s.id);
        self.series.push(s);
        (self.adapt, self.refit_y) = (true, true);
    }

    /// Vorverarbeitung auf die gleiche Spalte der anderen angehakten Dateien übertragen.
    fn propagate(&mut self, i: usize) {
        self.paused = false;
        let s = &self.series[i];
        let (id, key, steps, rate) = (s.id, s.key.clone(), for_others(&s.steps), s.rate);
        let targets = self.targets(s.doc);
        for o in self.series.iter_mut().filter(|o| o.id != id && o.key == key && targets.contains(&o.doc)) {
            if o.steps != steps || o.rate != rate {
                o.steps = steps.clone();
                o.rate = rate;
                o.stale = true;
            }
        }
    }

    /// Dateiliste: Haken bestimmen, für welche Dateien die Einstellungen gelten. Liefert eine angeklickte Datei.
    pub fn files_ui(&mut self, ui: &mut Ui, docs: &[&Document], active: u64, dark: bool) -> Option<u64> {
        self.refresh(docs);
        self.current = active;
        if docs.len() < 2 {
            return None;
        }
        let (peers, on) = (self.peers(active), self.targets(active));
        let by_doc = self.by_doc();
        let mut pick = None;
        kit::section(ui, "dateien", format!("Dateien ({} von {} gemeinsam)", on.len(), docs.len()), true, |ui| {
            let all = format!("Gleicher Kopf ({})", peers.len());
            let hints = ["Alle offenen Dateien mit denselben Spaltennamen anhaken", "Die gewählte Datei wieder einzeln einstellen"];
            match kit::buttons(ui, &[(&all, hints[0], peers.len() > 1), ("Nur diese", hints[1], on.len() > 1)]) {
                Some(0) => {
                    for id in peers.iter().filter(|id| !on.contains(id)) {
                        self.join(docs, active, *id);
                    }
                }
                Some(_) => self.leave(active),
                None => {}
            }
            egui::ScrollArea::vertical().id_salt("dateiliste").max_height(180.0).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for d in docs {
                    kit::row(ui, |ui| {
                        let mut v = on.contains(&d.id);
                        let hint = if d.id == active {
                            "Die gewählte Datei gehört immer dazu."
                        } else {
                            "Angehakt: Spaltenauswahl, X-Achse und Vorverarbeitung gelten auch für diese Datei."
                        };
                        let r = ui.add_enabled(d.id != active && self.names.contains_key(&d.id), egui::Checkbox::without_text(&mut v));
                        if r.on_hover_text(hint).on_disabled_hover_text(hint).changed() {
                            if v { self.join(docs, active, d.id) } else { self.leave(d.id) }
                        }
                        if let Some(slot) = self.doc_slots.get(&d.id).filter(|_| by_doc) {
                            kit::swatch(ui, colors::series(*slot, dark));
                        }
                        let drawn = self.series.iter().any(|s| s.doc == d.id);
                        if kit::entry(ui, &d.name, d.id == active, if drawn { 28.0 } else { 0.0 }).clicked() {
                            pick = Some(d.id);
                        }
                        if drawn {
                            let shown = !self.hidden.contains(&d.id);
                            let eye = if shown { icons::EYE } else { icons::EYE_OFF };
                            if kit::icon(ui, eye, false).on_hover_text("Kurven dieser Datei ein- oder ausblenden").clicked() {
                                if shown {
                                    self.hidden.insert(d.id)
                                } else {
                                    self.adapt = true;
                                    self.hidden.remove(&d.id)
                                };
                            }
                        }
                    });
                }
            });
        });
        pick
    }

    fn many_docs(&self) -> bool {
        self.series.iter().any(|s| s.doc != self.series[0].doc)
    }

    fn one_column(&self) -> bool {
        self.series.iter().all(|s| s.key == self.series[0].key)
    }

    /// Ohne Vorgabe erhält beim Dateivergleich jede Spalte ihr eigenes Diagramm.
    fn stacking(&self) -> Stack {
        let auto = if self.many_docs() && !self.one_column() { Stack::Column } else { Stack::Together };
        self.stack.unwrap_or(auto)
    }

    /// Steht die Farbe für die Datei statt für die Spalte?
    fn by_doc(&self) -> bool {
        self.many_docs() && (self.one_column() || self.stacking() == Stack::Column)
    }

    fn slot(&self, s: &Series) -> usize {
        if self.by_doc() { self.doc_slots.get(&s.doc).copied().unwrap_or(s.slot) } else { s.slot }
    }

    fn visible(&self, s: &Series) -> bool {
        s.visible && !self.hidden.contains(&s.doc)
    }

    /// Kurven, deren Dateien verschiedene X-Achsen benutzen, liegen nie aufeinander.
    fn mixed_x(&self) -> bool {
        let mut v = self.series.iter().filter(|s| self.visible(s));
        v.next().is_some_and(|a| v.any(|s| s.x_name != a.x_name))
    }

    fn equalise_x(&mut self, docs: &[&Document]) {
        self.refresh(docs);
        let Some(s) = self.series.iter().find(|s| Some(s.id) == self.selected).or(self.series.first()) else { return };
        let (x, from) = (s.x, s.doc);
        let all: Vec<Option<Axis>> = docs.iter().map(|d| self.map_axis(x, from, d)).collect();
        // Fehlt die Spalte irgendwo, ist die Zeilennummer der gemeinsame Nenner.
        let ok = docs.iter().zip(&all).all(|(d, x)| x.is_some() || !self.series.iter().any(|s| s.doc == d.id));
        for (d, x) in docs.iter().zip(all) {
            self.put_x(d, if ok { x.unwrap_or(Axis::Row) } else { Axis::Row });
        }
    }

    /// Erste Spalte als X, wenn sie nach Zeit oder einer stetig steigenden Größe aussieht.
    pub fn guess_x(doc: &Document) -> Axis {
        let v = &doc.view;
        if let Some(pair) = v.date_clock() {
            return pair;
        }
        if v.n_cols() < 2 || v.n_cols() > 200 || v.kind(0) == Kind::Text {
            return Axis::Row;
        }
        let (n, kind) = (v.n_data_rows().min(200), v.kind(0));
        let vals: Vec<f64> =
            (0..n).filter_map(|i| crate::core::parse::parse_as(v.cell(v.fmt.data_start + i, 0).as_bytes(), kind, v.fmt.decimal)).collect();
        let rising = vals.len() as u64 == n && n > 2 && vals.windows(2).all(|w| w[0] <= w[1]) && vals[0] < vals[vals.len() - 1];
        if rising { Axis::Col(v.col_src(0)) } else { Axis::Row }
    }

    /// Liefert die Namen der Dateien, denen die Spalte fehlt.
    pub fn set_x(&mut self, docs: &[&Document], id: u64, x: Axis) -> Vec<String> {
        self.refresh(docs);
        let targets = self.targets(id);
        let mut missing = vec![];
        for d in docs.iter().filter(|d| targets.contains(&d.id)) {
            match self.map_axis(x, id, d) {
                Some(x) => self.put_x(d, x),
                None => missing.push(d.name.clone()),
            }
        }
        missing
    }

    /// Sichtbare Kurven, deren Werte fertig gerechnet sind
    pub fn samples(&self, docs: &[&Document]) -> Vec<Sample> {
        let file = |id: u64| docs.iter().find(|d| d.id == id).map_or(String::new(), |d| d.name.clone());
        let ready = self.series.iter().filter(|s| self.visible(s) && !s.unsettled(Form::Line));
        ready
            .filter_map(|s| {
                let c = s.curve.as_ref()?;
                Some(Sample {
                    id: s.id,
                    doc: s.doc,
                    col: s.col,
                    name: s.name.clone(),
                    file: file(s.doc),
                    x_name: if s.x == Axis::Row { "Zeilennummer".into() } else { s.x_name.clone() },
                    y_name: if s.unit.is_empty() { s.name.clone() } else { format!("{} [{}]", s.name, s.unit) },
                    x_kind: s.x_kind,
                    x: c.x.clone(),
                    y: c.y.clone(),
                    sorted: c.sorted,
                    dx: s.dx,
                    dy: s.dy,
                    plain: s.work().is_empty(),
                })
            })
            .collect()
    }

    pub fn chosen(&self) -> Option<u64> {
        self.selected
    }

    /// Beschreibt jede Kurve mit allem, was an ihr verändert ist.
    pub fn describe(&self, docs: &[&Document]) -> Vec<String> {
        let file = |id: u64| docs.iter().find(|d| d.id == id).map_or("", |d| d.name.as_str());
        let x = |s: &Series| if s.x == Axis::Row { "Zeilennummer".to_owned() } else { s.x_name.clone() };
        self.series.iter().map(|s| format!("„{}“ aus {} über {}{}", s.name, file(s.doc), x(s), s.work())).collect()
    }

    /// Zeichnet `y` einer Datei über der neuen Achse `x`, die aus der Datei `source` stammt. Andere Dateien
    /// behalten ihre Achse. Kurven der Quelle entfallen: Sie hätten ein anderes X, und ihre Werte stehen jetzt in `id`.
    pub fn show_linked(&mut self, docs: &[&Document], id: u64, source: u64, x: Axis, y: usize) {
        self.refresh(docs);
        let Some(d) = docs.iter().find(|d| d.id == id) else { return };
        self.series.retain(|s| s.doc != source);
        self.put_x(d, x);
        if let Some(key) = self.names.get(&id).and_then(|k| k.names.keys.get(y)).cloned() {
            self.add(docs, d, y, &key);
        }
        let src = d.view.col_src(y);
        self.selected = self.series.iter().find(|s| s.doc == id && s.col == src).map(|s| s.id);
    }

    fn put_x(&mut self, doc: &Document, x: Axis) {
        self.paused = false;
        // Für eine andere Größe passt die Lage der eigenen X-Achse nicht mehr.
        self.axes.forget_file(doc.id);
        self.default_x.insert(doc.id, x);
        for s in self.series.iter_mut().filter(|s| s.doc == doc.id) {
            s.x = x;
            s.update_x(doc);
            s.raw = None;
        }
        self.fit = true;
    }

    /// Nach geänderten Einleseeinstellungen: alles neu laden und einpassen.
    pub fn reparsed(&mut self, doc: &Document) {
        if self.default_x.get(&doc.id).is_some_and(|x| doc.view.axis_info(*x).is_none()) {
            self.default_x.remove(&doc.id);
        }
        self.series.iter_mut().filter(|s| s.doc == doc.id).for_each(|s| s.raw = None);
        self.fit = true;
    }

    pub fn close_doc(&mut self, id: u64) {
        self.series.retain(|s| s.doc != id);
        self.loads.retain(|l| l.doc != id);
        self.axes.forget_file(id);
        self.default_x.remove(&id);
        self.doc_slots.remove(&id);
        self.hidden.remove(&id);
        self.team.remove(&id);
    }

    /// Nach dem Speichern wird die Datei neu geöffnet: Kurven auf das neue Dokument umhängen.
    pub fn rebind(&mut self, old: u64, new: &Document, order: &[ColSrc]) {
        let map = |c: ColSrc| order.iter().position(|o| *o == c).map(|i| ColSrc::Orig(i as u32));
        self.loads.retain(|l| l.doc != old);
        self.axes.rename_file(old, new.id);
        self.series.retain_mut(|s| {
            if s.doc != old {
                return true;
            }
            s.doc = new.id;
            s.raw_rev = 0;
            s.x = s.x.map(map).unwrap_or(Axis::Row);
            match map(s.col) {
                Some(c) => {
                    s.col = c;
                    true
                }
                None => false,
            }
        });
        if let Some(t) = self.team.remove(&old) {
            self.team.insert(new.id, t);
        }
        if let Some(s) = self.doc_slots.remove(&old) {
            self.doc_slots.insert(new.id, s);
        }
        if self.hidden.remove(&old) {
            self.hidden.insert(new.id);
        }
        if let Some(x) = self.default_x.remove(&old) {
            self.default_x.insert(new.id, x.map(map).unwrap_or(Axis::Row));
        }
    }

    /// Voreinstellungen für automatische Bildschirmfotos.
    pub fn demo(&mut self, mode: &str) {
        if mode.starts_with("bestfit") {
            self.fit_opts.scale = mode == "bestfit";
            if mode != "bestfit" {
                self.series.iter_mut().for_each(|s| s.steps = vec![Step::Zero(ZeroRef::FirstN(100))]);
            }
            self.open_fit();
        }
        self.stack = (mode == "getrennt").then_some(Stack::Unit);
        if mode == "achsen" {
            self.set_axes(OwnY::Curve, true);
        }
        if mode == "dunkel" {
            for s in &mut self.series {
                s.steps = vec![Step::Zero(ZeroRef::FirstN(1000)), Step::Lowpass { hz: 5.0, order: 4 }];
            }
        }
        if mode == "messen-eine" {
            self.measure = MeasureOpts { models: [true, false, false, false], poly: true, degree: 5, power: true, ..Default::default() };
            self.set_tool(Some(Tool::Measure));
        }
        if mode == "messen" {
            self.measure = MeasureOpts { models: [true, true, false, false], std: true, ..Default::default() };
            self.set_tool(Some(Tool::Measure));
        }
        if mode == "loeschen" {
            self.set_tool(Some(Tool::Erase));
        }
        if mode == "nullabgleich" && !self.series.is_empty() {
            let areas = vec![Area::frame([1.0, -1e3], [6.0, 1e3]), Area { x: [8.0, 10.0], y: None }];
            self.series[0].steps = vec![Step::Zero(ZeroRef::Areas(areas))];
            self.pick_zero(0);
        }
    }

    #[cfg(test)]
    pub fn set_steps(&mut self, i: usize, steps: Vec<Step>) {
        self.series[i].steps = steps;
        self.series[i].stale = true;
        self.propagate(i);
    }

    #[cfg(test)]
    pub fn set_one_plot(&mut self) {
        self.stack = Some(Stack::Together);
    }

    #[cfg(test)]
    pub fn selected_doc(&self) -> Option<u64> {
        self.series.iter().find(|s| Some(s.id) == self.selected).map(|s| s.doc)
    }

    /// Wo Kurve `i` im Diagramm liegt
    #[cfg(test)]
    pub fn drawn(&self, i: usize) -> [f64; 4] {
        fit_bounds_raw(std::iter::once(&self.series[i]), self.form).unwrap()
    }

    /// Sichtbarer Bereich des ersten Diagramms
    #[cfg(test)]
    pub fn shown_bounds(&self) -> [f64; 4] {
        self.last_bounds
    }

    #[cfg(test)]
    pub fn max_y(&self, i: usize) -> Option<f64> {
        self.series[i].curve.as_ref()?.bounds.map(|b| b[3])
    }

    /// Bricht alles ab, was gerade läuft. Weiter geht es erst auf Wunsch.
    pub fn cancel(&mut self) -> Option<&'static str> {
        if self.cancel_fit() {
            return Some("Best-Fit abgebrochen.");
        }
        if !self.busy() {
            if self.marks.take().is_some() {
                return Some("Auswahl beendet.");
            }
            return self.picking.take().map(|_| "Auswahl für den Nullabgleich beendet.");
        }
        let what = if self.loads.is_empty() { "Berechnung abgebrochen." } else { "Laden abgebrochen." };
        self.loads.clear();
        for s in &mut self.series {
            s.stale |= s.job.take().is_some();
            s.spec_job = None;
        }
        self.paused = true;
        Some(what)
    }

    pub fn busy(&self) -> bool {
        self.fit_busy().is_some() || !self.loads.is_empty() || self.series.iter().any(|s| s.job.is_some() || s.spec_job.is_some())
    }

    /// Was gerade geladen oder gerechnet wird.
    pub fn work(&self) -> Option<kit::Busy> {
        if let Some(b) = self.fit_busy() {
            return Some(b);
        }
        if let Some(l) = self.loads.iter().min_by(|a, b| a.job.progress.fraction().total_cmp(&b.job.progress.fraction())) {
            let mut b = kit::Busy::of(&l.job, "Spalten werden geladen");
            b.detail = match self.loads.len() {
                1 => format!("{} Spalten", l.cols.iter().filter(|c| **c != Axis::Row).count()).replace("1 Spalten", "1 Spalte"),
                n => format!("{n} Dateien"),
            };
            return Some(b);
        }
        if let Some(s) = self.series.iter().find(|s| s.job.is_some()) {
            let title = if s.steps.is_empty() { "Kurve wird aufgebaut" } else { "Filter werden gerechnet" };
            let mut b = kit::Busy::of(s.job.as_ref()?, title);
            b.detail = s.name.clone();
            return Some(b);
        }
        let s = self.series.iter().find(|s| s.spec_job.is_some())?;
        let mut b = kit::Busy::of(s.spec_job.as_ref()?, "Spektrum wird gerechnet");
        b.detail = s.name.clone();
        Some(b)
    }

    /// Lädt fehlende Spalten und startet die Verarbeitung.
    pub fn update(&mut self, docs: &[&Document]) {
        self.refresh(docs);
        self.files = docs.iter().map(|d| (d.id, d.name.clone())).collect();
        let mut loads = std::mem::take(&mut self.loads);
        loads.retain(|l| match l.job.poll() {
            Poll::Pending => docs.iter().any(|d| d.id == l.doc && d.stamp == l.rev),
            Poll::Failed | Poll::Ready(None) => false,
            Poll::Ready(Some(cols)) => {
                let get = |a: Axis| l.cols.iter().position(|x| *x == a).map(|i| cols[i].clone());
                for s in self.series.iter_mut().filter(|s| s.doc == l.doc && (s.raw.is_none() || s.raw_rev != l.rev)) {
                    if let (Some(x), Some(y)) = (get(s.x), get(Axis::Col(s.col))) {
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

        // Eine neue Einheit ändert nur die Beschriftung, die Werte bleiben geladen.
        for s in &mut self.series {
            if let Some((d, c)) = docs.iter().find(|d| d.id == s.doc && d.ready()).and_then(|d| Some((d, d.view.col_pos(s.col)?))) {
                s.unit = d.view.col_unit(c);
            }
        }
        self.series.retain(|s| docs.iter().find(|d| d.id == s.doc).is_some_and(|d| (0..d.view.n_cols()).any(|c| d.view.col_src(c) == s.col)));
        self.series.iter_mut().for_each(Series::collect);
        self.sync_picking();
        self.sync_zero();
        self.sync_marks();
        if self.paused {
            return;
        }
        for d in docs.iter().filter(|d| d.ready()) {
            if self.loads.iter().any(|l| l.doc == d.id) {
                continue;
            }
            let mut need: Vec<Axis> = vec![];
            for s in self.series.iter_mut().filter(|s| s.doc == d.id && (s.raw.is_none() || s.raw_rev != d.stamp)) {
                if d.view.axis_info(s.x).is_none() {
                    s.x = Axis::Row; // X-Spalte wurde gelöscht
                }
                if let Some(c) = d.view.col_pos(s.col) {
                    s.name = d.view.col_name(c);
                    s.unit = d.view.col_unit(c);
                }
                s.update_x(d);
                for a in [s.x, Axis::Col(s.col)] {
                    if !need.contains(&a) {
                        need.push(a);
                    }
                }
            }
            if need.is_empty() {
                continue;
            }
            let (view, axes) = (d.view.clone(), need.clone());
            self.loads.push(Load {
                doc: d.id,
                rev: d.stamp,
                cols: need,
                job: Job::spawn("Spalten laden", move |p| view.axis_values(&axes, p).map(|v| v.into_iter().map(Arc::new).collect())),
            });
        }
        for s in &mut self.series {
            s.start((self.form == Form::Spectrum).then_some(&self.spec));
        }
    }

    // ---- Bedienfelder ----------------------------------------------------------------

    /// Gruppen im Menüband für Diagramme; `true` verlangt das Fenster zum Auswerten der Kurven.
    pub fn ribbon(&mut self, ui: &mut Ui, table: &mut bool, docs: &[&Document]) -> bool {
        kit::group(ui, "Diagrammtyp", |ui| {
            let form = self.form;
            let mut pick = |ui: &mut Ui, list: &[(Form, icons::Icon, &str)]| {
                for (f, icon, n) in list {
                    if kit::small(ui, icon, n, form == *f).clicked() {
                        self.form = *f;
                        self.fit = true;
                    }
                }
            };
            kit::column(ui, |ui| {
                pick(ui, &[(Form::Line, icons::LINE, "Linie"), (Form::Scatter, icons::SCATTER, "Punkte"), (Form::Bar, icons::BAR, "Balken")]);
            });
            kit::column(ui, |ui| {
                pick(ui, &[(Form::Histogram, icons::HISTOGRAM, "Histogramm"), (Form::Spectrum, icons::SPECTRUM, "Spektrum")]);
                if form == Form::Histogram {
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        ui.label("Klassen ");
                        ui.add(super::num(&mut self.bins).range(2..=2000));
                    });
                } else if kit::small(ui, icons::SCATTER, "Messpunkte", self.markers).on_hover_text("Punkte auf Linien zeigen").clicked() {
                    self.markers = !self.markers;
                }
            });
        });
        kit::group(ui, "Aufteilung", |ui| {
            let now = self.stacking();
            kit::column(ui, |ui| {
                for (s, icon, n) in [
                    (Stack::Together, icons::ONE, "Ein Bild"),
                    (Stack::Unit, icons::PER_UNIT, "Je Einheit"),
                    (Stack::Column, icons::PER_COLUMN, "Je Spalte"),
                ] {
                    if kit::small(ui, icon, n, now == s).on_hover_text("Mehrere Diagramme untereinander teilen sich die X-Achse.").clicked() {
                        self.stack = Some(s);
                        self.fit = true;
                    }
                }
            });
            ui.add_enabled_ui(matches!(self.form, Form::Line | Form::Scatter), |ui| {
                let own = self.own_axes() != (OwnY::Shared, false);
                let hint = "Mehrere Y-Achsen, je Einheit oder je Kurve, und eine eigene X-Achse je Datei";
                let b = kit::big(ui, icons::AXES, "Achsen\n⏷", own).on_hover_text(hint);
                kit::panel(&b, "achsen", |ui| self.axes_menu(ui));
            });
        });
        kit::group(ui, "Ansicht", |ui| {
            if kit::big(ui, icons::FIT, "Alles\nzeigen", false).on_hover_text("Auch per Doppelklick ins Diagramm").clicked() {
                self.fit = true;
            }
            let wheel = "Geht auch mit dem Mausrad, mit Strg nur in X, mit Umschalt nur in Y";
            kit::column(ui, |ui| {
                let hint =
                    "Rechteck mit der linken Maustaste aufziehen. Mit der rechten Maustaste geht das immer, die mittlere verschiebt die Ansicht.";
                if kit::small(ui, icons::REGION, "Ausschnitt", self.box_zoom).on_hover_text(hint).clicked() {
                    self.box_zoom = !self.box_zoom;
                }
                let hint = "Passt Y an die Werte im sichtbaren X-Bereich an";
                if kit::small(ui, icons::FIT_Y, "Höhe", false).on_hover_text(hint).clicked() {
                    self.fit_y = true;
                }
                if kit::small(ui, icons::IMPORT, "Tabelle", *table).on_hover_text("Tabelle unter dem Diagramm zeigen").clicked() {
                    *table = !*table;
                }
            });
            kit::column(ui, |ui| {
                if kit::icon(ui, icons::ZOOM_IN, false).on_hover_text(format!("Größer. {wheel}")).clicked() {
                    self.zoom = 1.4;
                }
                if kit::icon(ui, icons::ZOOM_OUT, false).on_hover_text(format!("Kleiner. {wheel}")).clicked() {
                    self.zoom = 1.0 / 1.4;
                }
            });
        });
        let at = self.series.iter().position(|s| Some(s.id) == self.selected).or((!self.series.is_empty()).then_some(0));
        kit::group(ui, "Kurven", |ui| {
            kit::column(ui, |ui| {
                let hint = "Glätten, Tiefpass, Hochpass, Ausreißer und mehr. Einstellen und entfernen rechts unter „Vorverarbeitung“.";
                let used = at.is_some_and(|i| !self.series[i].steps.is_empty());
                let b = ui.add_enabled_ui(at.is_some(), |ui| kit::small(ui, icons::FILTER, "Filter ⏷", used)).inner.on_hover_text(hint);
                if let Some(i) = at {
                    let picked = kit::menu(&b, |ui| {
                        ui.label(RichText::new(format!("Für „{}“", self.series[i].name)).weak());
                        step_menu(ui, self.series[i].auto_rate)
                    });
                    if let Some(Some(step)) = picked {
                        self.selected = Some(self.series[i].id);
                        self.series[i].steps.push(step);
                        self.series[i].stale = true;
                        self.propagate(i);
                    }
                }
                let hint = "Werte auswählen, die im Mittel Null sein sollen: Rahmen ziehen oder Punkte anklicken. Gilt für die gewählte Kurve.";
                let can = at.is_some() && self.can_pick() && self.best.is_none();
                let b = ui.add_enabled_ui(can, |ui| kit::small(ui, icons::ZERO, "Nullabgleich", self.picking())).inner;
                if b.on_hover_text(hint).clicked() {
                    match at {
                        Some(i) if !self.picking() => self.pick_zero(i),
                        _ => self.stop_picking(),
                    }
                }
                let can = self.fittable();
                if bestfit::button(ui, self.best.is_some(), can) {
                    if self.best.is_some() { self.close_fit(false) } else { self.open_fit() }
                }
            });
            ui.add_enabled_ui(self.can_pick(), |ui| {
                let hint = "Kurve mit der Maus ziehen, um sie auszurichten. Geht auch ohne diesen Schalter mit gedrückter Umschalttaste. \
                            Die mittlere Maustaste verschiebt weiterhin die Ansicht. \
                            Nullabgleich und Best-Fit gehen vor: Sie setzen das Verschieben von Hand zurück.";
                kit::column(ui, |ui| {
                    if kit::small(ui, icons::MOVE, "Verschieben", self.moving).on_hover_text(hint).clicked() {
                        self.moving = !self.moving;
                        self.marks = None;
                        self.stop_picking();
                    }
                    let hint = "Macht alle Verschiebungen auf einmal rückgängig, auch die aus dem Best-Fit: Jede Kurve und Achse liegt \
                                wieder an ihrem Platz. Der Nullabgleich bleibt. Strg+Z holt die Verschiebungen zurück.";
                    let b = ui.add_enabled_ui(self.displaced(), |ui| kit::small(ui, icons::UNDO, "Rückgängig", false)).inner;
                    if b.on_hover_text(hint).on_disabled_hover_text("Es ist nichts verschoben.").clicked() {
                        self.reset_moves();
                    }
                    let special = self.lock != Lock::Free;
                    let b = kit::small(ui, icons::SNAP, "Optionen ⏷", special).on_hover_text("Richtung, Einrasten und einzelne Schritte");
                    kit::panel(&b, "einrasten", |ui| self.move_menu(ui, docs));
                });
            });
        });
        kit::group(ui, "Auswerten", |ui| self.tools_ribbon(ui))
    }

    /// Alles, was zum Verschieben gehört
    fn move_menu(&mut self, ui: &mut Ui, docs: &[&Document]) {
        ui.set_width(310.0);
        ui.label(RichText::new("Richtung").font(kit::bold(13.0)));
        let ways = [(Lock::Free, "Frei", "In X und Y"), (Lock::X, "Nur X", "Y bleibt, wie es ist"), (Lock::Y, "Nur Y", "X bleibt, wie es ist")];
        kit::choice(ui, &mut self.lock, &ways);
        ui.add_space(4.0);
        let items = [
            ("Schritt zurück", "Nimmt nur die letzte Verschiebung zurück", self.can_take_back()),
            ("Schritt vor", "Stellt eine zurückgenommene Verschiebung wieder her", self.can_redo_move()),
        ];
        match kit::buttons(ui, &items) {
            Some(0) => self.undo_move(),
            Some(_) => self.redo_move(docs),
            None => {}
        }
        ui.add_space(2.0);
        ui.separator();
        self.snap.ui(ui);
    }

    /// Hinweis über dem Diagramm, wenn Kurven verschiedene X-Achsen benutzen.
    pub fn needs_notice(&self) -> bool {
        self.mixed_x()
    }

    pub fn notice(&mut self, ui: &mut Ui, docs: &[&Document]) {
        kit::row(ui, |ui| {
            kit::warn(ui, "⚠ Die Kurven haben verschiedene X-Achsen und liegen deshalb nicht vergleichbar übereinander.");
            if ui.button("Angleichen").on_hover_text("Alle Dateien auf die X-Achse der gewählten Kurve umstellen").clicked() {
                self.equalise_x(docs);
            }
        });
    }

    /// Wie viele Messpunkte im Ausschnitt liegen und wie sie gezeichnet sind.
    pub fn strip(&mut self, ui: &mut Ui) {
        if self.picking() {
            self.pick_strip(ui);
            return;
        }
        if self.marks.is_some() {
            self.mark_strip(ui);
            return;
        }
        let [all, seen, drawn] = self.counts;
        let n = super::app::thousands;
        kit::row(ui, |ui| {
            if self.series.is_empty() {
                ui.label("Keine Kurve gewählt");
                return;
            }
            let loading = self.series.iter().any(|s| self.visible(s) && s.unsettled(self.form));
            if self.paused && loading {
                kit::warn(ui, "Abgebrochen. Das Diagramm ist nicht vollständig.");
                if ui.button("Fortsetzen").clicked() {
                    self.paused = false;
                }
                return;
            }
            let green = Color32::from_rgb(0x2e, 0x9e, 0x5b);
            let blue = kit::of(ui).accent;
            let (color, text) = match self.form {
                _ if loading => (ui.visuals().warn_fg_color, "Messpunkte werden geladen …".to_owned()),
                Form::Histogram => (green, format!("Vollständig: alle {} Messpunkte gezählt", n(all))),
                Form::Spectrum => (green, "Spektrum aus allen Messpunkten".to_owned()),
                _ if drawn >= seen => (green, format!("Vollständig: alle {} Messpunkte im Ausschnitt gezeichnet", n(seen))),
                Form::Bar => (blue, format!("Alle {} Messpunkte geladen, je Balken der Mittelwert aus {}", n(seen), n((seen / drawn.max(1)).max(2)))),
                _ => (blue, format!("Alle {} Messpunkte geladen, auf {} verdichtet. Höchst- und Tiefstwerte bleiben sichtbar", n(seen), n(drawn))),
            };
            let (dot, _) = ui.allocate_exact_size(vec2(12.0, 12.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.center(), 4.5, color);
            ui.label(text);
            if !loading && all > seen && !matches!(self.form, Form::Histogram | Form::Spectrum) {
                ui.label(RichText::new(format!("({} außerhalb des Ausschnitts)", n(all - seen))).weak());
            }
        });
    }

    pub fn side_panel(&mut self, ui: &mut Ui, docs: &[&Document], dark: bool) -> Option<Request> {
        let mut req = None;
        if self.series.is_empty() {
            kit::section(ui, "kurven", "Kurven", true, |ui| kit::note(ui, "Wähle links Spalten aus, um sie zu zeichnen."));
            return None;
        }
        let mut remove = None;
        let many_docs = self.many_docs();
        let slots: Vec<usize> = self.series.iter().map(|s| self.slot(s)).collect();
        let twins: Vec<bool> = self.series.iter().map(|s| self.series.iter().any(|o| o.id != s.id && o.key == s.key)).collect();
        // Gleiche Spalten verschiedener Dateien stehen beisammen.
        let mut order: Vec<usize> = (0..self.series.len()).collect();
        if many_docs {
            order.sort_by_key(|&i| self.series.iter().position(|s| s.key == self.series[i].key));
        }
        let title = format!("Kurven ({})", self.series.len());
        let max = ui.available_height() * 0.38;
        kit::section(ui, "kurven", title, true, |ui| {
            egui::ScrollArea::vertical().id_salt("kurvenliste").max_height(max).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let mut head = None;
                for i in order {
                    if many_docs && head.as_ref() != Some(&self.series[i].key) {
                        head = Some(self.series[i].key.clone());
                        kit::row(ui, |ui| ui.add(egui::Label::new(RichText::new(&self.series[i].name).font(kit::bold(12.5))).truncate()));
                    }
                    let s = &mut self.series[i];
                    let file = docs.iter().find(|d| d.id == s.doc).map_or("", |d| d.name.as_str());
                    let label = if many_docs { file } else { &s.name };
                    kit::row(ui, |ui| {
                        kit::swatch(ui, colors::series(slots[i], dark));
                        let eye = if s.visible { icons::EYE } else { icons::EYE_OFF };
                        if kit::icon(ui, eye, false).on_hover_text("Kurve ein- oder ausblenden").clicked() {
                            s.visible = !s.visible;
                            self.adapt |= s.visible;
                        }
                        let busy = s.job.is_some() || (s.curve.is_none() && !self.paused);
                        let room = 28.0 + if busy { 22.0 } else { 0.0 } + if s.fitted.is_some() { 28.0 } else { 0.0 };
                        if kit::entry(ui, label, self.selected == Some(s.id), room).clicked() {
                            self.selected = Some(s.id);
                        }
                        if let Some(f) = &s.fitted {
                            let hint = format!("Best-Fit auf {}. Ein Klick zeigt ihn unter „Vorverarbeitung“, dort lässt er sich löschen.", f.to);
                            if kit::icon(ui, icons::BEST_FIT, false).on_hover_text(hint).clicked() {
                                self.selected = Some(s.id);
                            }
                        }
                        if busy {
                            ui.add(egui::Spinner::new().size(14.0));
                        }
                        if kit::icon(ui, icons::CLOSE, false).on_hover_text("Entfernen").clicked() {
                            remove = Some(s.id);
                        }
                    });
                }
            });
            if slots.iter().any(|s| *s > 7) {
                kit::note(ui, "Ab 9 Kurven wiederholen sich Farben.");
            }
            if !self.series.iter().any(|s| Some(s.id) == self.selected) {
                kit::note(ui, "Klicke eine Kurve an, um sie zu bearbeiten.");
            }
        });
        if let Some(id) = remove {
            self.series.retain(|s| s.id != id);
        }
        if self.tool() == Some(Tool::Measure) {
            egui::ScrollArea::vertical().id_salt("messwerte").auto_shrink(false).show(ui, |ui| self.measure_ui(ui, dark));
            return None;
        }
        let i = self.series.iter().position(|s| Some(s.id) == self.selected)?;

        let before = (self.series[i].steps.clone(), self.series[i].rate);
        egui::ScrollArea::vertical().id_salt("eigenschaften").auto_shrink(false).show(ui, |ui| {
            let others: Vec<(u64, String)> = self
                .series
                .iter()
                .filter(|o| o.id != self.series[i].id)
                .map(|o| {
                    (
                        o.id,
                        if many_docs {
                            docs.iter().find(|d| d.id == o.doc).map_or(o.name.clone(), |d| format!("{} · {}", o.name, d.name))
                        } else {
                            o.name.clone()
                        },
                    )
                })
                .collect();
            let shared = self.targets(self.series[i].doc).len();
            if self.form == Form::Spectrum {
                self.spectrum_ui(ui, i);
            }
            let active = self.picking.as_ref().map(|p| p.step);
            let mut pick = Picker { active, time: self.series[i].x_kind.is_time(), can: self.can_pick() && self.best.is_none() };
            let fits = self.series.iter().filter(|s| s.fitted.is_some()).count();
            let calm = self.best.is_none();
            let mut unfit = None;
            kit::section(ui, "vorverarbeitung", "Vorverarbeitung", true, |ui| {
                let s = &mut self.series[i];
                if twins[i] {
                    kit::note(
                        ui,
                        if shared > 1 {
                            format!("Gilt für diese Spalte in {shared} angehakten Dateien.")
                        } else {
                            "Gilt nur für diese Datei.".into()
                        },
                    );
                }
                let (fitted, y_unit) = (s.fitted.clone(), s.unit.clone());
                let x_unit = if s.x_kind.is_time() { "s" } else { "" };
                let tail = |ui: &mut Ui| {
                    if let Some(f) = &fitted {
                        unfit = ui.add_enabled_ui(calm, |ui| f.card(ui, fits, x_unit, &y_unit)).inner;
                    }
                };
                if steps_ui(ui, &mut s.steps, s.auto_rate, Some(&mut pick), tail) {
                    s.stale = true;
                }
                if s.steps.iter().any(Step::needs_rate) && self.form != Form::Spectrum {
                    kit::prop(ui, "Abtastrate", "Werte je X-Einheit, bei Zeitachsen in Hz", |ui| {
                        let mut auto = s.rate.is_none();
                        if kit::check(ui, &mut auto, "aus X", "Berechnet die Abtastrate aus den Abständen der X-Werte. Ausschalten, um sie selbst einzutragen.").changed() {
                            s.rate = if auto { None } else { Some(s.auto_rate.unwrap_or(1000.0)) };
                            s.stale = true;
                        }
                        match &mut s.rate {
                            Some(r) => s.stale |= kit::wide(ui, super::num(r).speed(1.0).range(1e-9..=1e12).suffix(" Hz")).changed(),
                            None => {
                                ui.label(s.auto_rate.map_or("unbekannt".into(), fmt_num));
                            }
                        }
                    });
                    if s.x == Axis::Row {
                        kit::note(ui, "X ist die Zeilennummer: Frequenzen gelten je Zeile, sofern du keine Abtastrate angibst.");
                    }
                }
                if let Some(e) = &s.error {
                    kit::error(ui, e);
                }
                let (id, steps) = (s.id, s.steps.clone());
                if !steps.is_empty() && !others.is_empty() && kit::buttons(ui, &[("Auf alle Kurven anwenden", "", true)]).is_some() {
                    for o in self.series.iter_mut().filter(|o| o.id != id) {
                        o.steps = for_others(&steps);
                        o.stale = true;
                    }
                }
                let s = &self.series[i];
                if let Some(c) = &s.curve {
                    let can = (!s.steps.is_empty() || s.place()[1..] != [0.0, 1.0, 0.0]) && s.error.is_none() && s.hold.is_none();
                    let hint = "Schreibt das Ergebnis samt Verschiebung in Y, Faktor und Neigung in die Tabelle. Die Verschiebung in X bleibt eine reine Anzeigeoption.";
                    if kit::buttons(ui, &[("Als neue Spalte übernehmen", hint, can)]).is_some() {
                        req = Some(Request::AddColumn {
                            doc: s.doc,
                            name: format!("{} (bearbeitet)", s.name),
                            unit: s.unit.clone(),
                            vals: c.y.iter().map(|v| v + s.dy).collect(),
                            note: format!("aus „{}“{}", s.name, s.work()),
                        });
                    }
                }
            });
            match unfit {
                Some(bestfit::Drop::One) => self.drop_fit(Some(self.series[i].id)),
                Some(bestfit::Drop::All) => self.drop_fit(None),
                None => {}
            }
            if pick.active != active {
                self.picking = pick.active.map(|k| Picking::new(self.series[i].id, k));
                self.marks = None;
                self.paused = false;
            }
            kit::section(ui, "lage", "Verschiebung", false, |ui| {
                if self.best.is_some() {
                    kit::note(ui, "Solange das Best-Fit-Fenster offen ist, bestimmt es die Lage.");
                    return;
                }
                let s = &mut self.series[i];
                let was = s.place();
                let (wx, wy) = s.curve.as_ref().and_then(|c| c.bounds).map_or((1.0, 1.0), |b| (b[1] - b[0], b[3] - b[2]));
                let first = |v: &Col| -v.iter().copied().find(|v| v.is_finite()).unwrap_or(0.0);
                let start = s.curve.as_ref().map(|c| [first(&c.x), first(&c.y)]);
                for (k, (n, v, w)) in [("in X", &mut s.dx, wx), ("in Y", &mut s.dy, wy)].into_iter().enumerate() {
                    kit::prop_w(ui, 40.0, n, "", |ui| {
                        let room = vec2(ui.available_width() - 112.0, kit::ROW - 2.0);
                        ui.add_sized(room, super::num(v).speed((w / 1000.0).max(1e-9)).max_decimals(6));
                        if let Some(a) = start {
                            let b = egui::Button::new(RichText::new("Anfang auf 0").size(12.0));
                            if ui.add_sized(vec2(78.0, kit::ROW - 2.0), b).clicked() {
                                *v = a[k];
                            }
                        }
                        if kit::icon(ui, icons::RESET, false).on_hover_text("Verschiebung aufheben").clicked() {
                            *v = 0.0;
                        }
                    });
                }
                let more = [
                    ("Faktor", "Streckt die Werte, bevor sie verschoben werden", 1.0, 2, 0.001),
                    ("Neigung", "Zuschlag je X-Einheit, gerechnet ab dem ersten X", 0.0, 3, wy / wx.max(1e-300) / 1000.0),
                ];
                for (n, hint, none, k, step) in more {
                    let mut p = s.place();
                    kit::prop_w(ui, 60.0, n, hint, |ui| {
                        let room = vec2(ui.available_width() - 28.0, kit::ROW - 2.0);
                        ui.add_sized(room, super::num(&mut p[k]).speed(step.max(1e-12)).max_decimals(9));
                        if kit::icon(ui, icons::RESET, false).on_hover_text("Zurücksetzen").clicked() {
                            p[k] = none;
                        }
                    });
                    s.set_place(p);
                }
                // Ein zurückgesetzter Wert enthält auch keinen Best-Fit mehr.
                let now = s.place();
                if let Some(f) = &mut s.fitted {
                    (0..4).filter(|&k| now[k] != was[k] && now[k] == bestfit::NEUTRAL[k]).for_each(|k| f.by[k] = bestfit::NEUTRAL[k]);
                }
                let own = [self.x_key(&self.series[i]), self.y_key(&self.series[i])].map(|k| k.is_some());
                if own != [false; 2] {
                    let what = if own == [true; 2] { "Achsen" } else if own[0] { "X-Achse" } else { "Y-Achse" };
                    kit::note(ui, format!("Die Kurve hat eigene {what}. Ziehen im Diagramm versetzt dort nur die Achse, nicht die Werte hier."));
                }
                let items = [
                    ("Best-Fit …", "Findet die Lage, in der sich beliebig viele Kurven am besten decken.", self.fittable()),
                    ("Alle zurücksetzen", "Legt alle Kurven und Achsen wieder an ihren Platz. Lässt sich rückgängig machen.", self.displaced()),
                ];
                match kit::buttons(ui, &items) {
                    Some(0) => self.open_fit(),
                    Some(_) => self.reset_moves(),
                    None => {}
                }
            });
            let s = &self.series[i];
            if let Some(c) = &s.curve {
                kit::section(ui, "kennwerte", "Kennwerte", true, |ui| {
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
                        kit::value(ui, "Anzahl", &super::app::thousands(stats[0] as u64));
                        for (k, v) in [
                            ("Minimum", b[2] + s.dy),
                            ("Maximum", b[3] + s.dy),
                            ("Spanne", b[3] - b[2]),
                            ("Mittelwert", stats[1] + s.dy),
                            ("Standardabweichung", stats[2]),
                        ] {
                            kit::value(ui, k, &fmt_num(v));
                        }
                    } else {
                        kit::note(ui, "Die Spalte enthält keine Zahlen.");
                    }
                });
            }
        });
        if before != (self.series[i].steps.clone(), self.series[i].rate) {
            self.propagate(i);
        }
        req
    }

    // ---- Diagramm --------------------------------------------------------------------

    pub fn show(&mut self, ui: &mut Ui, docs: &[&Document], dark: bool) {
        self.area = ui.available_rect_before_wrap();
        if self.series.is_empty() {
            ui.centered_and_justified(|ui| ui.label("Wähle links eine oder mehrere Spalten aus."));
            return;
        }
        self.sync_axes();
        self.track(ui.ctx(), docs);
        let mut groups: Vec<Vec<usize>> = vec![];
        let stack = self.stacking();
        let together = |a: &Series, b: &Series| match stack {
            Stack::Together => true,
            Stack::Unit => a.unit == b.unit,
            Stack::Column => a.key == b.key,
        };
        for (i, s) in self.series.iter().enumerate().filter(|(_, s)| self.visible(s)) {
            match groups.iter_mut().find(|g| together(&self.series[g[0]], s)) {
                Some(g) => g.push(i),
                None => groups.push(vec![i]),
            }
        }
        if groups.is_empty() {
            ui.centered_and_justified(|ui| ui.label("Alle Kurven sind ausgeblendet."));
            return;
        }
        let n = groups.len().max(1);
        let h = (ui.available_height() - 4.0 * (n - 1) as f32) / n as f32;
        let keys: Vec<String> = groups
            .iter()
            .map(|g| match stack {
                _ if self.form == Form::Histogram => format!("Histogramm {}", self.series[g[0]].id),
                Stack::Together => "alle".into(),
                Stack::Unit => format!("Einheit {}", self.series[g[0]].unit),
                Stack::Column => format!("Spalte {}", self.series[g[0]].key),
            })
            .collect();
        self.seen.retain(|k, _| keys.contains(k));
        let settled = !self.series.iter().any(|s| self.visible(s) && s.unsettled(self.form));
        if settled && std::mem::take(&mut self.adapt) {
            self.fit |= !self.zoomed || !self.in_view(&groups, &keys);
            self.added.clear();
        }
        let fit = std::mem::take(&mut self.fit);
        // Weiter einpassen, bis alle Kurven auf dem neuesten Stand sind: Eine eben geänderte X-Achse
        // zeigt bis dahin noch die alten Werte.
        if fit && !settled {
            self.fit = true;
        }
        let many_docs = self.many_docs();
        if self.refit_y && settled {
            (self.fit_y, self.refit_y) = (true, false);
        }
        let check = settled && self.series.iter_mut().fold(false, |a, s| std::mem::take(&mut s.fresh) || a);
        if fit {
            self.zoomed = false;
        }
        let (zoom, fit_y) = (std::mem::replace(&mut self.zoom, 1.0), std::mem::take(&mut self.fit_y));
        self.counts = [0; 3];
        // Gleich viel Platz in allen Diagrammen, damit die X-Achsen untereinander stehen
        let axes = groups.iter().map(|g| self.lines(g, false, docs, dark).len()).max().unwrap_or(0);
        for (k, g) in groups.iter().enumerate() {
            self.plot(ui, docs, dark, g, &keys[k], k, n, h, View { fit, fit_y, check, zoom, axes }, many_docs);
        }
    }

    /// Ist im gewählten Ausschnitt noch etwas zu sehen, auch von jeder neuen Kurve?
    fn in_view(&self, groups: &[Vec<usize>], keys: &[String]) -> bool {
        let [a, b, ..] = self.last_bounds;
        let there = |i: usize, b: &[f64; 4]| self.series[i].y_range(b[0], b[1], self.form).is_some_and(|(lo, hi)| lo <= b[3] && hi >= b[2]);
        let any = groups.iter().zip(keys).any(|(g, k)| self.seen.get(k).is_some_and(|b| g.iter().any(|&i| there(i, b))));
        any && groups.iter().flatten().all(|&i| !self.added.contains(&self.series[i].id) || self.series[i].y_range(a, b, self.form).is_some())
    }

    #[allow(clippy::too_many_arguments)]
    fn plot(
        &mut self,
        ui: &mut Ui,
        docs: &[&Document],
        dark: bool,
        group: &[usize],
        key: &str,
        k: usize,
        n: usize,
        h: f32,
        view: View,
        many_docs: bool,
    ) {
        let form = self.form;
        let hist = form == Form::Histogram;
        let spec = form == Form::Spectrum;
        let fit = view.fit;
        let shift = ui.input(|i| i.modifiers.shift);
        let picking = self.picking.as_ref().and_then(|p| group.iter().copied().find(|&i| self.series[i].id == p.series));
        let marking = self.marks.is_some() && !hist && !spec;
        let moving = (self.moving || shift) && !hist && !spec && picking.is_none() && !marking && self.best.is_none();
        let box_zoom = self.box_zoom && !moving && picking.is_none() && !marking;
        let first = &self.series[group[0]];
        let same = |f: &dyn Fn(&Series) -> &str| {
            let a = f(first).to_owned();
            group.iter().all(|&i| f(&self.series[i]) == a).then_some(a)
        };
        let axis = |name: String, unit: &str| if unit.is_empty() { name } else { format!("{name} [{unit}]") };
        let y_name = same(&|s| &s.key).map_or(String::new(), |_| first.name.clone());
        let y_unit = same(&|s| &s.unit).unwrap_or_default();
        let y_label = match (spec, y_name.is_empty() && !y_unit.is_empty()) {
            (true, _) => self.amp_label(&y_name, &y_unit),
            (_, true) => format!("[{y_unit}]"),
            _ => axis(y_name, &y_unit),
        };
        let x_label = if spec { self.freq_label(group) } else { same(&|s| &s.x_name).unwrap_or_else(|| "X".into()) };
        let log = spec && self.spec.log;
        let time = !hist && !spec && group.iter().all(|&i| self.series[i].x_kind.is_time());

        // Eigene Achsen stehen links neben und unter dem Diagramm.
        let shown: Vec<usize> = (0..self.series.len()).filter(|&i| self.visible(&self.series[i])).collect();
        let (own_y, own_x) = self.own_axes();
        let own_y = own_y != OwnY::Shared;
        let y_lines = self.lines(group, false, docs, dark);
        let x_lines = if k + 1 == n { self.lines(&shown, true, docs, dark) } else { vec![] };
        let full = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), h));
        let room = |n: usize, each: f32, all: f32| each * (n as f32).min((all * 0.6 / each).floor());
        let (left, below) = (room(view.axes, axes::WIDTH, full.width()), room(x_lines.len(), axes::HEIGHT, h));
        let inner = Rect::from_min_max(full.min + vec2(left, 0.0), full.max - vec2(0.0, below));
        let me = group.iter().copied().find(|&i| Some(self.series[i].id) == self.selected).unwrap_or(group[0]);
        // Gitter und Zeigerwert richten sich nach der Achse der gewählten Kurve.
        let lead_y = self.lines(&[me], false, docs, dark).pop();
        let lead_x = self.lines(&[me], true, docs, dark).pop();
        let lead = [&lead_x, &lead_y].map(|l| l.as_ref().map_or(Place::ONE, |l| l.place));

        let id = ui.scope_id().with(("diagramm", key));
        let kind = if time { first.x_kind } else { Kind::Number };
        let plain = if log { |v: f64| fmt_num(10f64.powf(v)) } else { fmt_num };
        let fmt_x = move |v: f64, step: f64| if time { super::fmt_time(v, step) } else { plain(v) };
        let mut plot = Plot::new(id)
            .id(id)
            .width(inner.width())
            .height(inner.height())
            .show_axes([!own_x, !own_y])
            .allow_drag(!moving && !box_zoom && picking.is_none() && !marking)
            .allow_scroll(false)
            .allow_zoom(false)
            .allow_double_click_reset(false)
            .boxed_zoom_pointer_button(if box_zoom { egui::PointerButton::Primary } else { egui::PointerButton::Secondary })
            .allow_axis_zoom_drag(true)
            .x_axis_label(if hist {
                y_label.clone()
            } else if k + 1 == n {
                x_label
            } else {
                String::new()
            })
            .y_axis_label(if hist { "Anzahl".to_owned() } else { y_label })
            .x_axis_formatter(move |m: GridMark, r: &_| super::fmt_mark(m, r, kind, plain))
            .y_axis_formatter(|m: GridMark, _: &_| fmt_num(m.value))
            .y_axis_min_width(68.0)
            .grid_color(grid_color(dark))
            .coordinates_formatter(
                Corner::LeftBottom,
                CoordinatesFormatter::new(move |p, _| {
                    format!("X {}   Y {}", fmt_x(lead[0].from(p.x), 0.001), fmt_num(lead[1].from(p.y)))
                }),
            );
        if let Some(l) = lead_y {
            plot = plot.y_grid_spacer(move |i| axes::grid(&l, &i));
        }
        if let Some(l) = lead_x {
            plot = plot.x_grid_spacer(move |i| axes::grid(&l, &i));
        } else if time {
            plot = plot.x_grid_spacer(egui_plot::uniform_grid_spacer(super::time_grid));
        } else if log {
            plot = plot.x_grid_spacer(spectrum::decades);
        }
        if group.len() > 1 {
            plot = plot.legend(Legend::default().position(Corner::RightTop));
        }
        if n > 1 && !hist {
            plot = plot.link_axis(ui.scope_id().with("x"), [true, false]).link_cursor(ui.scope_id().with("x"), [true, false]);
        }
        let slots: Vec<usize> = group.iter().map(|&i| self.slot(&self.series[i])).collect();
        let short = self.by_doc();
        let label = |s: &Series| match docs.iter().find(|d| d.id == s.doc) {
            Some(d) if many_docs && short => d.name.clone(),
            Some(d) if many_docs => format!("{} · {}", s.name, d.name),
            _ => s.name.clone(),
        };
        // Am Messpunkt stehen die Werte der eigenen Achse.
        let maps: Vec<(String, [Place; 2])> = group
            .iter()
            .map(|&i| {
                let s = &self.series[i];
                let off = |p: Place, d: f64| Place { k: p.k, b: p.b - p.k * d };
                (label(s), if spec || hist { [Place::ONE; 2] } else { [off(s.map[0], s.dx), off(s.map[1], s.dy)] })
            })
            .collect();
        plot = plot.label_formatter(move |p| match p {
            egui_plot::HoverPosition::NearDataPoint { plot_name, position, .. } => {
                let m = maps.iter().find(|m| m.0 == *plot_name).map_or([Place::ONE; 2], |m| m.1);
                Some(format!("{plot_name}\nX: {}\nY: {}", fmt_x(m[0].from(position.x), 0.001), fmt_num(m[1].from(position.y))))
            }
            egui_plot::HoverPosition::Elsewhere { .. } => None,
        });
        let bins = self.bins;
        let markers = self.markers;
        let selected = self.selected;
        let series = &mut self.series;
        let mut counts = [0u64; 3];
        // Ein neues Diagramm kennt seinen Bereich noch nicht.
        let known = self.seen.get(key).copied();
        let (zoomed, last) = (self.zoomed && !self.seen.is_empty(), self.last_bounds);
        let fit = fit || known.is_none() && (hist || !zoomed);
        let mut set = fit;
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner));
        let out = plot.show(&mut child, |pui| {
            let px = pui.transform().frame().size();
            super::middle_pan(pui);
            let mut bounds = pui.plot_bounds();
            if fit {
                if let Some(b) = fit_bounds(group.iter().map(|&i| &series[i]), form) {
                    // Bei gekoppelter X-Achse gilt der Bereich aller Diagramme.
                    let mut b = b;
                    if n > 1 && !hist {
                        if let Some(all) = fit_bounds(shown.iter().map(|&i| &series[i]), form) {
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
            let new = known.is_none() && !fit;
            if (view.fit_y || view.check && !fit || new) && !hist {
                let (a, b) = if new { (last[0], last[1]) } else { (bounds.min()[0], bounds.max()[0]) };
                let y = group.iter().filter_map(|&i| series[i].y_range(a, b, form));
                let all = y.reduce(|p, q| (p.0.min(q.0), p.1.max(q.1)));
                let must = view.fit_y || new;
                if let Some((lo, hi)) = all.filter(|y| must || !fits(*y, (bounds.min()[1], bounds.max()[1]), zoomed)) {
                    set = true;
                    let pad = if hi > lo { (hi - lo) * 0.06 } else { lo.abs().max(1.0) * 0.5 };
                    bounds = PlotBounds::from_min_max([a, lo - pad], [b, hi + pad]);
                    pui.set_plot_bounds(bounds);
                }
            }
            if view.zoom != 1.0 {
                pui.zoom_bounds(egui::Vec2::splat(view.zoom), bounds.center());
            }
            if pui.response().hovered() {
                let (d, pinch, m) = pui.ctx().input(|i| (i.smooth_scroll_delta(), i.zoom_delta(), i.modifiers));
                let f = ((d.x + d.y) / 250.0).exp() * pinch;
                if f != 1.0 {
                    pui.zoom_bounds_around_hovered(vec2(if m.shift || m.alt { 1.0 } else { f }, if m.command { 1.0 } else { f }));
                }
            }
            for (k, &i) in group.iter().enumerate() {
                let s = &mut series[i];
                let color = colors::series(slots[k], dark);
                let name = label(s);
                let Some(c) = s.shown(form) else { continue };
                if c.bounds.is_none() {
                    continue;
                }
                counts[0] += c.x.len() as u64;
                if hist {
                    histogram(pui, &c, s.dy, bins, &name, color, s.id);
                    continue;
                }
                let geo = s.geometry(&c, &bounds, px, if spec { Form::Line } else { form });
                counts[1] += c.within(s.map[0].from(bounds.min()[0]), s.map[0].from(bounds.max()[0]));
                counts[2] += geo.iter().map(|g| g.len() as u64).sum::<u64>();
                let hl = selected == Some(s.id) && group.len() > 1;
                match form {
                    Form::Line | Form::Spectrum => {
                        for part in geo.iter() {
                            let w = if hl { 2.5 } else { 1.8 };
                            if part.len() > 1 {
                                let pts = PlotPoints::new(part.clone());
                                pui.line(Line::new(name.clone(), pts).id(s.id).color(color).width(w));
                            }
                            if part.len() == 1 || (markers && !spec && part.len() < 3000) {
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
        ui.advance_cursor_after_rect(full);
        for (i, l) in y_lines.iter().enumerate().take((left / axes::WIDTH) as usize) {
            let x = inner.min.x - axes::WIDTH * i as f32;
            self.axis_ui(ui, l, Rect::from_x_y_ranges(x - axes::WIDTH + 4.0..=x, out.transform.frame().y_range()), &out.transform);
        }
        for (i, l) in x_lines.iter().enumerate().take((below / axes::HEIGHT) as usize) {
            let y = inner.max.y + axes::HEIGHT * i as f32;
            self.axis_ui(ui, l, Rect::from_x_y_ranges(out.transform.frame().x_range(), y + 2.0..=y + axes::HEIGHT - 2.0), &out.transform);
        }
        self.counts = std::array::from_fn(|i| self.counts[i] + counts[i]);
        let b = out.transform.bounds();
        let now = [b.min()[0], b.max()[0], b.min()[1], b.max()[1]];
        if k == 0 {
            self.last_bounds = now;
        }
        if hist {
            self.seen.insert(key.to_owned(), now);
        } else {
            // Was nicht das Programm eingestellt hat, hat jemand so gewählt.
            let moved = |b: [f64; 4]| (0..4).any(|i| (b[i] - now[i]).abs() > 1e-6 * (now[i | 1] - now[i & 2]).abs());
            self.zoomed |= view.zoom != 1.0 || !set && known.is_some_and(moved);
            self.seen.insert(key.to_owned(), now);
        }
        if out.response.double_clicked() && !moving && picking.is_none() && !marking {
            self.fit = true;
        }
        if marking && picking.is_none() {
            self.mark_ui(ui, group, &out.response, &out.transform, dark);
        } else if out.response.clicked_by(egui::PointerButton::Primary) && picking.is_none() && !hist && self.best.is_none() {
            // Ein Klick auf eine Kurve wählt sie aus.
            if let Some(p) = out.response.interact_pointer_pos() {
                self.selected = self.nearest_at(group, &out.transform, p).filter(|n| n.0 <= 12.0).map(|n| n.1).or(self.selected);
            }
        }
        if let Some(i) = picking {
            self.pick_ui(ui, i, &out.response, &out.transform);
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
                (self.grabbed, self.pin) = at.and_then(|p| self.nearest(group, t, p)).unzip();
                if self.grabbed.is_some() {
                    self.selected = self.grabbed;
                }
            }
            if r.dragged_by(egui::PointerButton::Primary) {
                // Die ersten Bildpunkte verbraucht die Erkennung des Ziehens; ohne sie hinge die Kurve dem Zeiger nach.
                let whole = || ui.input(|i| Some(i.pointer.latest_pos()? - i.pointer.press_origin()?));
                let d = if r.drag_started() { whole().unwrap_or(r.drag_delta()) } else { r.drag_delta() };
                let v = t.dvalue_dpos();
                if let Some(i) = self.series.iter().position(|s| Some(s.id) == self.grabbed) {
                    let old = self.position(i);
                    if r.drag_started() {
                        self.free = old;
                    }
                    if self.lock != Lock::Y {
                        self.free[0] += d.x as f64 * v[0];
                    }
                    if self.lock != Lock::X {
                        self.free[1] += d.y as f64 * v[1];
                    }
                    let free = [self.free[0] - old[0], self.free[1] - old[1]];
                    let hit = if self.snap.on && !ui.input(|i| i.modifiers.alt) { self.snap(group, i, t, free, self.pin) } else { None };
                    let mut to = self.free;
                    if let Some(h) = hit {
                        if self.lock != Lock::Y {
                            to[0] += h.by[0];
                        }
                        if self.lock != Lock::X {
                            to[1] += h.by[1];
                        }
                        let p = t.position_from_point(&egui_plot::PlotPoint::new(h.at[0], h.at[1]));
                        let c = ui.visuals().strong_text_color();
                        ui.painter().with_clip_rect(*t.frame()).circle_stroke(p, 8.0, egui::Stroke::new(2.0, c));
                    }
                    self.set_position(i, to);
                }
            }
            // Feinjustierung mit den Pfeiltasten, ein Bildpunkt je Druck
            if r.hovered() {
                let v = t.dvalue_dpos();
                let key = |k| ui.input(|i| i.num_presses(k)) as f64;
                let (kx, ky) = (key(Key::ArrowRight) - key(Key::ArrowLeft), key(Key::ArrowDown) - key(Key::ArrowUp));
                if let Some(i) = self.series.iter().position(|s| Some(s.id) == self.selected).filter(|_| (kx, ky) != (0.0, 0.0)) {
                    let p = self.position(i);
                    self.set_position(i, [p[0] + kx * v[0], p[1] + ky * v[1]]);
                }
            }
        }
        if out.response.drag_stopped() {
            self.grabbed = None;
        }
    }
}

impl Series {
    /// Verarbeitung und Lage in Worten, mit Doppelpunkt davor; leer bei unveränderten Werten
    fn work(&self) -> String {
        let mut w: Vec<String> = self.steps.iter().map(Step::describe).collect();
        for (n, v, none) in [("Faktor", self.factor, 1.0), ("Neigung", self.tilt, 0.0), ("Versatz in X", self.dx, 0.0), ("Versatz in Y", self.dy, 0.0)] {
            if v != none {
                w.push(format!("{n} {v}"));
            }
        }
        if w.is_empty() { String::new() } else { format!(": {}", w.join(", ")) }
    }

    #[cfg(test)]
    pub fn curve_x(&self) -> Option<Col> {
        self.curve.as_ref().map(|c| c.x.clone())
    }

    #[cfg(test)]
    pub fn limits(&self) -> Option<[f64; 4]> {
        self.curve.as_ref()?.bounds
    }

    /// Was die Darstellungsform zeichnet: die Kurve selbst oder ihr Spektrum.
    fn shown(&self, form: Form) -> Option<Arc<Curve>> {
        if form == Form::Spectrum { self.spec.clone()? } else { self.curve.clone() }
    }

    fn unsettled(&self, form: Form) -> bool {
        self.raw.is_none() || self.stale || self.bent || self.job.is_some() || self.curve.is_none() || (form == Form::Spectrum && (self.spec.is_none() || self.spec_job.is_some()))
    }

    /// Kleinster und größter Wert im sichtbaren X-Bereich.
    fn y_range(&self, a: f64, b: f64, form: Form) -> Option<(f64, f64)> {
        let c = self.shown(form)?;
        let [mx, my] = self.map;
        if c.sorted {
            let i = c.x.partition_point(|v| mx.to(*v) < a);
            let j = c.x.partition_point(|v| mx.to(*v) <= b).max(i);
            return c.minmax(i, j).map(|(l, h)| (my.to(c.y[l]), my.to(c.y[h])));
        }
        let y = c.x.iter().zip(&c.y[..]).filter(|(x, y)| (a..=b).contains(&mx.to(**x)) && y.is_finite()).map(|(_, y)| my.to(*y));
        y.fold(None, |s, v| Some(s.map_or((v, v), |(l, h): (f64, f64)| (l.min(v), h.max(v)))))
    }

    fn update_x(&mut self, doc: &Document) {
        (self.x_name, self.x_kind) = doc.view.axis_info(self.x).unwrap_or_else(|| ("X".into(), Kind::Number));
        if self.x == Axis::Row {
            self.x_name = "Zeile".into();
        }
    }

    /// Nimmt fertige Ergebnisse entgegen.
    fn collect(&mut self) {
        if let Some(j) = &self.job {
            match j.poll() {
                Poll::Pending => {}
                Poll::Ready((plain, c, zero, e)) => {
                    self.fresh |= self.curve.is_some();
                    self.zero_at = zero;
                    (self.plain, self.curve) = (Some(plain), Some(c));
                    (self.spec, self.spec_job, self.spec_info) = (None, None, None);
                    self.error = e;
                    self.job = None;
                }
                Poll::Failed => {
                    self.error = Some("Verarbeitung fehlgeschlagen".into());
                    self.job = None;
                }
            }
        }
        match self.spec_job.as_ref().map(Job::poll) {
            Some(Poll::Ready((c, info))) => (self.spec, self.spec_info, self.spec_job) = (Some(c.map(Arc::new)), Some(info), None),
            Some(Poll::Failed) => {
                (self.spec, self.spec_info, self.spec_job) = (Some(None), Some(Err("Das Spektrum ließ sich nicht rechnen.".into())), None)
            }
            _ => {}
        }
    }

    /// Startet, was noch zu rechnen ist.
    fn start(&mut self, spectrum: Option<&dsp::SpecOpts>) {
        let calm = !self.stale && !self.bent && self.job.is_none();
        if let (Some(o), Some(c), true) = (spectrum, &self.curve, calm) {
            // Das alte Spektrum bleibt stehen, bis das mit den neuen Einstellungen fertig ist.
            if self.spec_for != *o || self.spec.is_none() && self.spec_job.is_none() {
                let (c, o, rate) = (c.clone(), o.clone(), self.rate.or(self.auto_rate).unwrap_or(f64::NAN));
                self.spec_for = o.clone();
                self.spec_job = Some(Job::spawn("Spektrum", move |p| {
                    let mut r = dsp::spectrum(&c.x, &c.y, rate, &o, p);
                    let curve = r.as_mut().ok().map(|s| {
                        let (mut f, a) = (std::mem::take(&mut s.freq), std::mem::take(&mut s.amp));
                        if o.log {
                            f.iter_mut().for_each(|f| *f = f.log10());
                        }
                        Curve::new(Arc::new(f), Arc::new(a))
                    });
                    (curve, r)
                }));
            }
        }
        let (factor, tilt) = if self.hold.is_some() { (1.0, 0.0) } else { (self.factor, self.tilt) };
        let bend = move |c: Arc<Curve>| {
            if factor == 1.0 && tilt == 0.0 {
                return c;
            }
            let x0 = crate::fit::origin(&c.x);
            let y = c.x.iter().zip(&c.y[..]).map(|(x, y)| factor * y + if tilt == 0.0 { 0.0 } else { tilt * (x - x0) }).collect();
            Arc::new(Curve::new(c.x.clone(), Arc::new(y)))
        };
        if self.stale {
            if let Some((x, y)) = self.raw.clone() {
                (self.stale, self.bent) = (false, false);
                let steps = self.steps[..self.hold.unwrap_or(usize::MAX).min(self.steps.len())].to_vec();
                let rate = self.rate.or(self.auto_rate).unwrap_or(f64::NAN);
                self.job = Some(Job::spawn("Kurve berechnen", move |p| {
                    let mut v = y.clone();
                    let (mut error, mut zero) = (None, None);
                    if !steps.is_empty() {
                        let mut own = (*y).clone();
                        match dsp::apply_zero(&x, &mut own, &steps, rate, p) {
                            Ok(z) => (v, zero) = (Arc::new(own), z),
                            Err(e) => error = Some(e),
                        }
                    }
                    let plain = Arc::new(Curve::new(x, v));
                    (plain.clone(), bend(plain), zero, error)
                }));
            }
        } else if self.bent && self.job.is_none() {
            if let Some(plain) = self.plain.clone() {
                self.bent = false;
                let (zero, error) = (self.zero_at, self.error.clone());
                self.job = Some(Job::spawn("Kurve berechnen", move |_| (plain.clone(), bend(plain), zero, error)));
            }
        }
    }

    /// Auf die Bildschirmauflösung verdichtete Punkte, zwischengespeichert je Ansicht.
    fn geometry(&mut self, c: &Arc<Curve>, b: &PlotBounds, px: egui::Vec2, form: Form) -> Arc<Vec<Vec<[f64; 2]>>> {
        let (lo, hi) = (b.min(), b.max());
        let m = self.map;
        let key: GeoKey = (
            Arc::as_ptr(c) as usize,
            [lo[0].to_bits(), hi[0].to_bits(), lo[1].to_bits(), hi[1].to_bits()],
            [m[0].k.to_bits(), m[0].b.to_bits(), m[1].k.to_bits(), m[1].b.to_bits()],
            px.x as u32,
            px.y as u32,
            form,
        );
        if let Some((k, g)) = &self.geo {
            if *k == key {
                return g.clone();
            }
        }
        let g = Arc::new(thin(c, [lo[0], hi[0], lo[1], hi[1]], m, px, form));
        self.geo = Some((key, g.clone()));
        g
    }
}

/// Gewünschte Änderung der Ansicht in diesem Bild
#[derive(Clone, Copy)]
struct View {
    fit: bool,
    fit_y: bool,
    /// Kurven haben neue Werte: Höhe anpassen, falls sie nicht mehr in den Ausschnitt passen
    check: bool,
    zoom: f32,
    /// Zahl der eigenen Y-Achsen, für die Platz bleibt
    axes: usize,
}

/// Passt der Wertebereich `y` noch in die sichtbare Höhe? Ein selbst gewählter Ausschnitt darf weniger zeigen.
fn fits(y: (f64, f64), view: (f64, f64), zoomed: bool) -> bool {
    let (span, height) = (y.1 - y.0, view.1 - view.0);
    if !zoomed {
        return y.0 >= view.0 && y.1 <= view.1 && span >= height / 3.0;
    }
    let both = y.1.min(view.1) - y.0.max(view.0);
    both >= 0.0 && both >= 0.5 * span.min(height)
}

/// Reduziert eine Kurve auf das, was am Bildschirm unterscheidbar ist. Extremwerte bleiben erhalten.
fn thin(c: &Curve, b: [f64; 4], m: [Place; 2], px: egui::Vec2, form: Form) -> Vec<Vec<[f64; 2]>> {
    let (x, y) = (&c.x[..], &c.y[..]);
    let pt = |i: usize| [m[0].to(x[i]), m[1].to(y[i])];
    let w = px.x.max(50.0) as usize;
    if c.sorted && matches!(form, Form::Line | Form::Bar) {
        let i0 = x.partition_point(|&v| m[0].to(v) < b[0]).saturating_sub(1);
        let i1 = (x.partition_point(|&v| m[0].to(v) <= b[1]) + 1).min(x.len());
        let n = i1.saturating_sub(i0);
        if form == Form::Bar {
            let k = n.div_ceil(w.min(1200)).max(1);
            let bars = (i0..i1).step_by(k).filter_map(|a| {
                let r = a..(a + k).min(i1);
                let (s, k) = r.clone().filter(|&i| y[i].is_finite()).fold((0.0, 0), |(s, k), i| (s + y[i], k + 1));
                (k > 0).then(|| [m[0].to((x[r.start] + x[r.end - 1]) / 2.0), m[1].to(s / k as f64)])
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
    fit_bounds_raw(series, form).map(|mut b| {
        if form == Form::Bar {
            (b[2], b[3]) = (b[2].min(0.0), b[3].max(0.0));
        }
        let pad = |a: f64, z: f64, f: f64| if z > a { (z - a) * f } else { a.abs().max(1.0) * 0.5 };
        let (px, py) = (pad(b[0], b[1], 0.02), pad(b[2], b[3], 0.06));
        [b[0] - px, b[1] + px, b[2] - py, b[3] + py]
    })
}

/// Bereich, den die Kurven im Diagramm einnehmen
fn fit_bounds_raw<'a>(series: impl Iterator<Item = &'a Series>, form: Form) -> Option<[f64; 4]> {
    let mut b: Option<[f64; 4]> = None;
    for s in series {
        let Some(c) = s.shown(form).and_then(|c| c.bounds) else { continue };
        let [x, y] = s.map;
        let c = [x.to(c[0]), x.to(c[1]), y.to(c[2]), y.to(c[3])];
        b = Some(b.map_or(c, |b| [b[0].min(c[0]), b[1].max(c[1]), b[2].min(c[2]), b[3].max(c[3])]));
    }
    b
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
    let bars = counts.iter().enumerate().map(|(i, &n)| Bar::new(b[2] + dy + (i as f64 + 0.5) * w, n as f64).width(w * 0.92)).collect();
    pui.bar_chart(BarChart::new(name, bars).id(id).color(color.gamma_multiply(0.85)));
}

/// Auswahl eines neuen Schritts, Grenzfrequenzen passend zur Abtastrate.
fn step_menu(ui: &mut Ui, rate: Option<f64>) -> Option<Step> {
    let mut pick = None;
    let all = Step::ALL;
    let mut all = all.iter();
    for (k, (group, n)) in Step::GROUPS.iter().enumerate() {
        if k > 0 {
            ui.separator();
        }
        ui.label(RichText::new(*group).weak());
        for (name, s) in all.by_ref().take(*n) {
            if ui.button(*name).clicked() {
                pick = Some(s.clone().tuned(rate));
            }
        }
    }
    pick
}

/// Liste der Schritte. `tail` zeichnet, was danach noch mit der Kurve geschieht.
pub fn steps_ui(
    ui: &mut Ui,
    steps: &mut Vec<Step>,
    rate: Option<f64>,
    mut picker: Option<&mut Picker>,
    tail: impl FnOnce(&mut Ui),
) -> bool {
    const L: f32 = 104.0;
    let mut changed = false;
    let mut act = None;
    for (i, s) in steps.iter_mut().enumerate() {
        let a = kit::card(ui, &format!("{}. {}", i + 1, s.name()), i > 0, |ui| {
            let mut num = |ui: &mut Ui, label: &str, v: &mut usize, lo: usize, hi: usize| {
                changed |= kit::prop_w(ui, L, label, "", |ui| kit::wide(ui, super::num(v).range(lo..=hi))).changed();
            };
            let real = |ui: &mut Ui, label: &str, d: DragValue<'_>| kit::prop_w(ui, L, label, "", |ui| kit::wide(ui, d)).changed();
            match s {
                Step::Zero(z) => {
                    let pick = |z: &ZeroRef| match z {
                        ZeroRef::FirstN(_) => "Erste n Werte",
                        ZeroRef::Areas(_) => "Gewählte Werte",
                        ZeroRef::Mean => "Mittelwert",
                        ZeroRef::Min => "Minimum",
                    };
                    kit::prop_w(ui, L, "Null ist", "", |ui| {
                        kit::combo(ui, ("null", i), pick(z), |ui| {
                            for o in [ZeroRef::FirstN(100), ZeroRef::Areas(vec![]), ZeroRef::Mean, ZeroRef::Min] {
                                if ui.selectable_label(pick(z) == pick(&o), pick(&o)).clicked() && pick(z) != pick(&o) {
                                    if let (ZeroRef::Areas(_), Some(p)) = (&o, picker.as_deref_mut()) {
                                        p.active = p.can.then_some(i);
                                    }
                                    *z = o;
                                    changed = true;
                                }
                            }
                        });
                    });
                    match z {
                        ZeroRef::FirstN(n) => changed |= real(ui, "Anzahl", super::num(n).range(1..=100_000_000)),
                        ZeroRef::Areas(list) => changed |= zero::areas_ui(ui, list, i, picker.as_deref_mut()),
                        _ => {}
                    }
                }
                Step::MovingAvg(n) | Step::Median(n) | Step::Rms(n) => num(ui, "Fenster", n, 1, 1_000_001),
                Step::Connect(n) => num(ui, "Höchstens", n, 1, 1_000_001),
                Step::SavGol { window, order } => {
                    num(ui, "Fenster", window, 3, 9999);
                    num(ui, "Ordnung", order, 1, 6);
                }
                Step::Lowpass { hz, order } | Step::Highpass { hz, order } => {
                    num(ui, "Ordnung", order, 1, 8);
                    changed |= real(ui, "Grenzfrequenz", freq(hz));
                }
                Step::Exponential(a) => changed |= real(ui, "Gewicht neu", super::num(a).speed(0.005).range(1e-6..=1.0).max_decimals(6)),
                Step::Hampel { window, sigma } => {
                    num(ui, "Fenster", window, 3, 9999);
                    changed |= real(ui, "Schwelle (σ)", super::num(sigma).speed(0.05).range(0.1..=100.0).max_decimals(2));
                }
                Step::Bandpass { lo, hi, order } | Step::Bandstop { lo, hi, order } => {
                    num(ui, "Ordnung", order, 1, 8);
                    changed |= real(ui, "Frequenz von", freq(lo));
                    changed |= real(ui, "Frequenz bis", freq(hi));
                }
                Step::Scale { factor, offset } => {
                    changed |= real(ui, "Faktor", super::num(factor).speed(0.01).max_decimals(9));
                    changed |= real(ui, "Zuschlag", super::num(offset).speed(0.01).max_decimals(9));
                }
                Step::Detrend | Step::Derivative | Step::Integral | Step::Abs | Step::Normalize => {}
            }
        });
        if let Some(a) = a {
            act = Some((i, a));
        }
    }
    tail(ui);
    // Danach stimmen die Nummern der Schritte nicht mehr.
    if let (Some(_), Some(p)) = (&act, picker) {
        p.active = None;
    }
    match act {
        Some((i, kit::CardAct::Remove)) => {
            steps.remove(i);
            changed = true;
        }
        Some((i, kit::CardAct::Up)) => {
            steps.swap(i, i - 1);
            changed = true;
        }
        None => {}
    }
    let b = kit::wide(ui, egui::Button::new("Schritt hinzufügen ⏷"));
    if let Some(Some(s)) = kit::menu(&b, |ui| step_menu(ui, rate)) {
        steps.push(s);
        changed = true;
    }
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
        let g = thin(&c, [0.0, n as f64, -10.0, 10.0], [Place::ONE; 2], vec2(1000.0, 500.0), Form::Line);
        assert_eq!(g.len(), 2, "Lücke trennt die Linie");
        let all: Vec<_> = g.iter().flatten().collect();
        assert!(all.len() < 4000);
        assert!(all.contains(&&[123_457.0, 9.0]) && all.contains(&&[700_001.0, -7.0]));
        let z = thin(&c, [123_400.0, 123_500.0, -10.0, 10.0], [Place::ONE; 2], vec2(1000.0, 500.0), Form::Line);
        assert!((100..110).contains(&z[0].len()));
    }

    #[test]
    fn achsenzeit() {
        let t = crate::core::parse::parse_time(b"2026-12-12 08:05:09.250").unwrap();
        assert_eq!(super::super::fmt_time(t, 0.01), "12.12. 08:05:09,25");
        assert_eq!(super::super::fmt_time(3661.0, 1.0), "01:01:01");
        assert_eq!(fmt_num(1234.5), "1234,5");
        assert_eq!(fmt_num(1000.0), "1000");
    }
}
