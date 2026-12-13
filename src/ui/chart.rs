//! Linien-, Punkt-, Balkendiagramme und Histogramme über mehrere Dateien.

use super::{colors, icons, kit};
use crate::core::calc::Names;
use crate::core::detect::Kind;
use crate::core::doc::Document;
use crate::core::job::{Job, Poll};
use crate::core::view::{Axis, ColSrc};
use crate::dsp::{self, Step, ZeroRef};
use eframe::egui::{self, Color32, DragValue, Id, Key, Pos2, Rect, RichText, Ui, vec2};
use egui_plot::{Bar, BarChart, CoordinatesFormatter, Corner, GridMark, Legend, Line, Plot, PlotBounds, PlotPoints, Points};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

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

type GeoKey = (usize, [u64; 4], [u64; 2], u32, u32, Form);
type Processed = (Arc<Curve>, Option<String>);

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
    raw: Option<(Col, Col)>,
    raw_rev: u64,
    curve: Option<Arc<Curve>>,
    pub error: Option<String>,
    job: Option<Job<Processed>>,
    spec: Option<Option<Arc<Curve>>>,
    spec_job: Option<Job<Option<Curve>>>,
    stale: bool,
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
    /// Beim Verschieben an ähnlichen markanten Punkten einrasten
    snap: bool,
    /// Verschiebung laut Maus, ohne Einrasten
    free: [f64; 2],
    stack: Option<Stack>,
    markers: bool,
    bins: usize,
    /// Dateien mit derselben Nummer teilen sich Auswahl, X-Achse und Vorverarbeitung.
    team: HashMap<u64, u64>,
    hidden: HashSet<u64>,
    doc_slots: HashMap<u64, usize>,
    names: HashMap<u64, Known>,
    /// Ausschnitt mit der linken Maustaste aufziehen
    box_zoom: bool,
    zoom: f32,
    fit_y: bool,
    #[cfg(test)]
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
            snap: true,
            free: [0.0; 2],
            stack: None,
            markers: false,
            bins: 80,
            team: HashMap::new(),
            hidden: HashSet::new(),
            doc_slots: HashMap::new(),
            names: HashMap::new(),
            box_zoom: false,
            zoom: 1.0,
            fit_y: false,
            #[cfg(test)]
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

impl Chart {
    pub fn has(&self, doc: u64, col: ColSrc) -> bool {
        self.series.iter().any(|s| s.doc == doc && s.col == col)
    }

    /// Liest die Spaltennamen neuer und geänderter Dateien und bildet Gruppen mit gleichem Kopf.
    fn refresh(&mut self, docs: &[&Document]) {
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
        let mine: Vec<_> = self.series.iter().filter(|s| s.doc == from).map(|s| (s.key.clone(), s.steps.clone(), s.rate)).collect();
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
        let (steps, rate) = like.map_or((vec![], None), |s| (s.steps.clone(), s.rate));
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
            raw: None,
            raw_rev: 0,
            curve: None,
            error: None,
            job: None,
            spec: None,
            spec_job: None,
            stale: false,
            geo: None,
        };
        s.update_x(doc);
        self.next_id += 1;
        self.series.push(s);
        self.fit = true;
    }

    /// Vorverarbeitung auf die gleiche Spalte der anderen angehakten Dateien übertragen.
    fn propagate(&mut self, i: usize) {
        let s = &self.series[i];
        let (id, key, steps, rate) = (s.id, s.key.clone(), s.steps.clone(), s.rate);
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

    fn put_x(&mut self, doc: &Document, x: Axis) {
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
        self.default_x.remove(&id);
        self.doc_slots.remove(&id);
        self.hidden.remove(&id);
        self.team.remove(&id);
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
        self.stack = (mode == "getrennt").then_some(Stack::Unit);
        if mode == "dunkel" {
            for s in &mut self.series {
                s.steps = vec![Step::Zero(ZeroRef::FirstN(1000)), Step::Lowpass { hz: 5.0, order: 4 }];
            }
        }
    }

    #[cfg(test)]
    pub fn set_steps(&mut self, i: usize, steps: Vec<Step>) {
        self.series[i].steps = steps;
        self.series[i].stale = true;
        self.propagate(i);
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

    pub fn busy(&self) -> bool {
        !self.loads.is_empty() || self.series.iter().any(|s| s.job.is_some() || s.spec_job.is_some())
    }

    /// Was gerade geladen oder gerechnet wird.
    pub fn work(&self) -> Option<kit::Busy> {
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
            s.update(self.form == Form::Spectrum);
        }
    }

    // ---- Bedienfelder ----------------------------------------------------------------

    /// Gruppen im Menüband für Diagramme
    pub fn ribbon(&mut self, ui: &mut Ui, table: &mut bool) {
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
                }
            });
        });
        kit::group(ui, "Aufteilung", |ui| {
            let now = self.stacking();
            kit::column(ui, |ui| {
                for (s, icon, n) in [
                    (Stack::Together, icons::ONE, "Ein Diagramm"),
                    (Stack::Unit, icons::PER_UNIT, "Je Einheit"),
                    (Stack::Column, icons::PER_COLUMN, "Je Spalte"),
                ] {
                    if kit::small(ui, icon, n, now == s).on_hover_text("Mehrere Diagramme untereinander teilen sich die X-Achse.").clicked() {
                        self.stack = Some(s);
                        self.fit = true;
                    }
                }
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
                if kit::small(ui, icons::ZOOM_IN, "Vergrößern", false).on_hover_text(wheel).clicked() {
                    self.zoom = 1.4;
                }
                if kit::small(ui, icons::ZOOM_OUT, "Verkleinern", false).on_hover_text(wheel).clicked() {
                    self.zoom = 1.0 / 1.4;
                }
            });
            kit::column(ui, |ui| {
                let hint = "Passt Y an die Werte im sichtbaren X-Bereich an";
                if kit::small(ui, icons::FIT_Y, "Höhe anpassen", false).on_hover_text(hint).clicked() {
                    self.fit_y = true;
                }
                if kit::small(ui, icons::SCATTER, "Messpunkte", self.markers).on_hover_text("Punkte auf Linien zeigen").clicked() {
                    self.markers = !self.markers;
                }
                if kit::small(ui, icons::IMPORT, "Tabelle darunter", *table).clicked() {
                    *table = !*table;
                }
            });
        });
        let at = self.series.iter().position(|s| Some(s.id) == self.selected).or((!self.series.is_empty()).then_some(0));
        kit::group(ui, "Kurven", |ui| {
            ui.add_enabled_ui(at.is_some(), |ui| {
                let hint = "Glätten, Tiefpass, Hochpass, Ausreißer und mehr. Einstellen und entfernen rechts unter „Vorverarbeitung“.";
                let b = kit::big(ui, icons::FILTER, "Filter\n⏷", at.is_some_and(|i| !self.series[i].steps.is_empty())).on_hover_text(hint);
                let Some(i) = at else { return };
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
            });
            ui.add_enabled_ui(!matches!(self.form, Form::Histogram | Form::Spectrum), |ui| {
                let hint = "Kurve mit der Maus ziehen, um sie auszurichten. Geht auch ohne diesen Schalter mit gedrückter Umschalttaste. \
                            Die mittlere Maustaste verschiebt weiterhin die Ansicht.";
                if kit::big(ui, icons::MOVE, "Ver-\nschieben", self.moving).on_hover_text(hint).clicked() {
                    self.moving = !self.moving;
                }
                kit::column(ui, |ui| {
                    for (l, icon, n) in [(Lock::X, icons::MOVE_X, "Nur X"), (Lock::Y, icons::FIT_Y, "Nur Y")] {
                        if kit::small(ui, icon, n, self.lock == l).on_hover_text("Verschieben auf eine Richtung beschränken").clicked() {
                            self.lock = if self.lock == l { Lock::Free } else { l };
                        }
                    }
                    let hint = "Rastet ein, wenn Spitzen, Täler oder Knicke zweier Kurven nah beieinanderliegen und ähnlich aussehen. \
                                Mit gedrückter Alt-Taste ziehst du kurz ohne Einrasten.";
                    if kit::small(ui, icons::SNAP, "Einrasten", self.snap).on_hover_text(hint).clicked() {
                        self.snap = !self.snap;
                    }
                });
            });
        });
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
    pub fn strip(&self, ui: &mut Ui) {
        let [all, seen, drawn] = self.counts;
        let n = super::app::thousands;
        kit::row(ui, |ui| {
            if self.series.is_empty() {
                ui.label("Keine Kurve gewählt");
                return;
            }
            let loading = self.series.iter().any(|s| self.visible(s) && s.unsettled(self.form));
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
                        }
                        let busy = s.job.is_some() || s.curve.is_none();
                        if kit::entry(ui, label, self.selected == Some(s.id), if busy { 50.0 } else { 28.0 }).clicked() {
                            self.selected = Some(s.id);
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
                if steps_ui(ui, &mut s.steps, s.auto_rate) {
                    s.stale = true;
                }
                if s.steps.iter().any(Step::needs_rate) || self.form == Form::Spectrum {
                    kit::prop(ui, "Abtastrate", "Werte je X-Einheit, bei Zeitachsen in Hz", |ui| {
                        let mut auto = s.rate.is_none();
                        if ui.checkbox(&mut auto, "aus X").changed() {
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
                let steps = s.steps.clone();
                if !steps.is_empty() && !others.is_empty() && kit::buttons(ui, &[("Auf alle Kurven anwenden", "", true)]).is_some() {
                    for o in &mut self.series {
                        o.steps = steps.clone();
                        o.stale = true;
                    }
                }
                let s = &self.series[i];
                if let Some(c) = &s.curve {
                    let can = (!s.steps.is_empty() || s.dy != 0.0) && s.error.is_none();
                    let hint = "Schreibt das Ergebnis samt Verschiebung in Y in die Tabelle. Die Verschiebung in X bleibt eine reine Anzeigeoption.";
                    if kit::buttons(ui, &[("Als neue Spalte übernehmen", hint, can)]).is_some() {
                        req = Some(Request::AddColumn {
                            doc: s.doc,
                            name: format!("{} (bearbeitet)", s.name),
                            unit: s.unit.clone(),
                            vals: c.y.iter().map(|v| v + s.dy).collect(),
                        });
                    }
                }
            });
            kit::section(ui, "lage", "Verschiebung", false, |ui| {
                let s = &mut self.series[i];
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
                if !others.is_empty() {
                    let mut target = None;
                    let b = kit::wide(ui, egui::Button::new("Ausrichten an ⏷"));
                    kit::menu(&b, |ui| {
                        for (id, name) in &others {
                            ui.menu_button(name, |ui| {
                                for (n, x, y) in [("in X und Y", true, true), ("nur in X", true, false), ("nur in Y", false, true)] {
                                    if ui.button(n).clicked() {
                                        target = Some((*id, x, y));
                                    }
                                }
                            });
                        }
                    });
                    b.on_hover_text("Findet die Verschiebung, bei der sich die Kurvenformen am besten decken.");
                    if let Some((id, x, y)) = target {
                        self.align(i, id, x, y);
                    }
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
        let fit = std::mem::take(&mut self.fit);
        // Weiter einpassen, bis alle Kurven auf dem neuesten Stand sind: Eine eben geänderte X-Achse
        // zeigt bis dahin noch die alten Werte.
        let form = self.form;
        if fit && self.series.iter().any(|s| self.visible(s) && s.unsettled(form)) {
            self.fit = true;
        }
        let many_docs = self.many_docs();
        let (zoom, fit_y) = (std::mem::replace(&mut self.zoom, 1.0), std::mem::take(&mut self.fit_y));
        self.counts = [0; 3];
        for (k, g) in groups.iter().enumerate() {
            self.plot(ui, docs, dark, g, k, n, h, View { fit, fit_y, zoom }, many_docs);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn plot(&mut self, ui: &mut Ui, docs: &[&Document], dark: bool, group: &[usize], k: usize, n: usize, h: f32, view: View, many_docs: bool) {
        let form = self.form;
        let hist = form == Form::Histogram;
        let spec = form == Form::Spectrum;
        let fit = view.fit;
        let shift = ui.input(|i| i.modifiers.shift);
        let moving = (self.moving || shift) && !hist && !spec;
        let box_zoom = self.box_zoom && !moving;
        let first = &self.series[group[0]];
        let same = |f: &dyn Fn(&Series) -> &str| {
            let a = f(first).to_owned();
            group.iter().all(|&i| f(&self.series[i]) == a).then_some(a)
        };
        let axis = |name: String, unit: &str| if unit.is_empty() { name } else { format!("{name} [{unit}]") };
        let y_name = same(&|s| &s.key).map_or(String::new(), |_| first.name.clone());
        let y_unit = same(&|s| &s.unit).unwrap_or_default();
        let y_label = if y_name.is_empty() && !y_unit.is_empty() { format!("[{y_unit}]") } else { axis(y_name, &y_unit) };
        let x_label = if spec { "Frequenz (1 / X-Einheit, bei Zeitachsen Hz)".into() } else { same(&|s| &s.x_name).unwrap_or_else(|| "X".into()) };
        let time = !hist && !spec && group.iter().all(|&i| self.series[i].x_kind.is_time());

        let id = ui.scope_id().with(("diagramm", k, hist));
        let kind = if time { first.x_kind } else { Kind::Number };
        let fmt_x = move |v: f64, step: f64| if time { super::fmt_time(v, step) } else { fmt_num(v) };
        let mut plot = Plot::new(id)
            .id(id)
            .height(h)
            .allow_drag(!moving && !box_zoom)
            .allow_scroll(false)
            .allow_zoom(false)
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
            .x_axis_formatter(move |m: GridMark, r: &_| super::fmt_mark(m, r, kind, fmt_num))
            .y_axis_formatter(|m: GridMark, _: &_| fmt_num(m.value))
            .y_axis_min_width(68.0)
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
        if time {
            plot = plot.x_grid_spacer(egui_plot::uniform_grid_spacer(super::time_grid));
        }
        if group.len() > 1 {
            plot = plot.legend(Legend::default().position(Corner::RightTop));
        }
        if n > 1 && !hist {
            plot = plot.link_axis(ui.scope_id().with("x"), [true, false]).link_cursor(ui.scope_id().with("x"), [true, false]);
        }
        let slots: Vec<usize> = group.iter().map(|&i| self.slot(&self.series[i])).collect();
        let short = self.by_doc();
        let shown: Vec<usize> = (0..self.series.len()).filter(|&i| self.visible(&self.series[i])).collect();
        let bins = self.bins;
        let markers = self.markers;
        let selected = self.selected;
        let series = &mut self.series;
        let mut counts = [0u64; 3];
        let out = plot.show(ui, |pui| {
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
            if view.fit_y && !hist {
                let (a, b) = (bounds.min()[0], bounds.max()[0]);
                let y = group.iter().filter_map(|&i| series[i].y_range(a, b, form));
                if let Some((lo, hi)) = y.reduce(|p, q| (p.0.min(q.0), p.1.max(q.1))) {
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
                let mut name = s.name.clone();
                if many_docs {
                    if let Some(d) = docs.iter().find(|d| d.id == s.doc) {
                        name = if short { d.name.clone() } else { format!("{name} · {}", d.name) };
                    }
                }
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
                counts[1] += c.within(bounds.min()[0] - s.offset(form).0, bounds.max()[0] - s.offset(form).0);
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
        self.counts = std::array::from_fn(|i| self.counts[i] + counts[i]);
        #[cfg(test)]
        if k == 0 {
            let b = out.transform.bounds();
            self.last_bounds = [b.min()[0], b.max()[0], b.min()[1], b.max()[1]];
        }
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
                if let Some(i) = self.series.iter().position(|s| Some(s.id) == self.grabbed) {
                    let old = [self.series[i].dx, self.series[i].dy];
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
                    let hit = if self.snap && !ui.input(|i| i.modifiers.alt) { self.snap(group, i, t, free) } else { None };
                    let mut to = self.free;
                    if let Some((by, at)) = hit {
                        if self.lock != Lock::Y {
                            to[0] += by[0];
                        }
                        if self.lock != Lock::X {
                            to[1] += by[1];
                        }
                        let p = t.position_from_point(&egui_plot::PlotPoint::new(at[0], at[1]));
                        let c = ui.visuals().strong_text_color();
                        ui.painter().with_clip_rect(*t.frame()).circle_stroke(p, 8.0, egui::Stroke::new(2.0, c));
                    }
                    (self.series[i].dx, self.series[i].dy) = (to[0], to[1]);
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

    /// Sucht zur frei gezogenen Kurve `i` den nächsten ähnlichen markanten Punkt einer anderen Kurve.
    /// `by`: Abstand der freien Lage von der gezeichneten. Liefert Korrektur und Einrastpunkt.
    fn snap(&self, group: &[usize], i: usize, t: &egui_plot::PlotTransform, by: [f64; 2]) -> Option<([f64; 2], [f64; 2])> {
        const REACH: f32 = 14.0;
        let geo = |i: usize| self.series[i].geo.as_ref().filter(|_| self.form == Form::Line).map(|g| features(&g.1, t));
        let mine = geo(i)?;
        let mut best: Option<(f32, [f64; 2], [f64; 2])> = None;
        for other in group.iter().filter(|o| **o != i).filter_map(|&o| geo(o)) {
            for (a, b) in mine.iter().flat_map(|a| other.iter().map(move |b| (a, b))) {
                // Ähnlich heißt: Die Kurve kommt und geht in fast derselben Richtung.
                let like = a.dir[0].dot(b.dir[0]).min(a.dir[1].dot(b.dir[1]));
                if like < 0.85 {
                    continue;
                }
                let gap = [b.at[0] - a.at[0] - by[0], b.at[1] - a.at[1] - by[1]];
                let px = t.dpos_dvalue();
                let d = vec2((gap[0] * px[0]) as f32, (gap[1] * px[1]) as f32);
                let far = match self.lock {
                    Lock::Free => d.length(),
                    Lock::X if d.y.abs() < 120.0 => d.x.abs(),
                    Lock::Y if d.x.abs() < 120.0 => d.y.abs(),
                    _ => continue,
                };
                let score = far + 10.0 * (1.0 - like);
                if far < REACH && best.is_none_or(|b| score < b.0) {
                    best = Some((score, gap, b.at));
                }
            }
        }
        best.map(|b| (b.1, b.2))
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
        group.iter().map(|&i| &self.series[i]).map(|s| (dist(s), s.id)).filter(|d| d.0.is_finite()).min_by(|a, b| a.0.total_cmp(&b.0)).map(|d| d.1)
    }
}

impl Series {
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

    fn offset(&self, form: Form) -> (f64, f64) {
        if form == Form::Spectrum { (0.0, 0.0) } else { (self.dx, self.dy) }
    }

    fn unsettled(&self, form: Form) -> bool {
        self.raw.is_none() || self.stale || self.job.is_some() || self.curve.is_none() || (form == Form::Spectrum && self.spec.is_none())
    }

    /// Kleinster und größter Wert im sichtbaren X-Bereich.
    fn y_range(&self, a: f64, b: f64, form: Form) -> Option<(f64, f64)> {
        let c = self.shown(form)?;
        let (dx, dy) = self.offset(form);
        if c.sorted {
            let i = c.x.partition_point(|v| v + dx < a);
            let j = c.x.partition_point(|v| v + dx <= b).max(i);
            return c.minmax(i, j).map(|(l, h)| (c.y[l] + dy, c.y[h] + dy));
        }
        let y = c.x.iter().zip(&c.y[..]).filter(|(x, y)| (a..=b).contains(&(*x + dx)) && y.is_finite()).map(|(_, y)| y + dy);
        y.fold(None, |s, v| Some(s.map_or((v, v), |(l, h): (f64, f64)| (l.min(v), h.max(v)))))
    }

    fn update_x(&mut self, doc: &Document) {
        (self.x_name, self.x_kind) = doc.view.axis_info(self.x).unwrap_or_else(|| ("X".into(), Kind::Number));
        if self.x == Axis::Row {
            self.x_name = "Zeile".into();
        }
    }

    fn update(&mut self, spectrum: bool) {
        if let Some(j) = &self.job {
            match j.poll() {
                Poll::Pending => {}
                Poll::Ready((c, e)) => {
                    self.curve = Some(c);
                    (self.spec, self.spec_job) = (None, None);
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
            Some(Poll::Ready(c)) => (self.spec, self.spec_job) = (Some(c.map(Arc::new)), None),
            Some(Poll::Failed) => (self.spec, self.spec_job) = (Some(None), None),
            _ => {}
        }
        if let (true, None, None, Some(c)) = (spectrum && !self.stale && self.job.is_none(), &self.spec, &self.spec_job, &self.curve) {
            let (c, rate) = (c.clone(), self.rate.or(self.auto_rate).unwrap_or(f64::NAN));
            self.spec_job = Some(Job::spawn("Spektrum", move |_| dsp::spectrum(&c.y, rate).map(|(f, a)| Curve::new(Arc::new(f), Arc::new(a)))));
        }
        if self.stale {
            if let Some((x, y)) = self.raw.clone() {
                self.stale = false;
                let steps = self.steps.clone();
                let rate = self.rate.or(self.auto_rate).unwrap_or(f64::NAN);
                self.job = Some(Job::spawn("Kurve berechnen", move |p| {
                    if steps.is_empty() {
                        return (Arc::new(Curve::new(x, y)), None);
                    }
                    let mut v = (*y).clone();
                    match dsp::apply_in(&x, &mut v, &steps, rate, p) {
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
        let (dx, dy) = if self.curve.as_ref().is_some_and(|o| Arc::ptr_eq(o, c)) { (self.dx, self.dy) } else { (0.0, 0.0) };
        let key: GeoKey = (
            Arc::as_ptr(c) as usize,
            [lo[0].to_bits(), hi[0].to_bits(), lo[1].to_bits(), hi[1].to_bits()],
            [dx.to_bits(), dy.to_bits()],
            px.x as u32,
            px.y as u32,
            form,
        );
        if let Some((k, g)) = &self.geo {
            if *k == key {
                return g.clone();
            }
        }
        let g = Arc::new(thin(c, [lo[0], hi[0], lo[1], hi[1]], dx, dy, px, form));
        self.geo = Some((key, g.clone()));
        g
    }
}

/// Gewünschte Änderung der Ansicht in diesem Bild
#[derive(Clone, Copy)]
struct View {
    fit: bool,
    fit_y: bool,
    zoom: f32,
}

/// Markanter Punkt einer gezeichneten Linie: Spitze, Tal oder Knick.
struct Feature {
    at: [f64; 2],
    /// Richtung davor und danach am Bildschirm
    dir: [egui::Vec2; 2],
}

/// Vereinfacht die Linie auf wenige Strecken (Douglas-Peucker) und nimmt deren deutliche Ecken.
/// Rauschen unter der Toleranz fällt dabei weg.
fn features(parts: &[Vec<[f64; 2]>], t: &egui_plot::PlotTransform) -> Vec<Feature> {
    const TOLERANCE: f32 = 5.0;
    let mut out = vec![];
    for part in parts {
        let p: Vec<Pos2> = part.iter().map(|q| t.position_from_point(&egui_plot::PlotPoint::new(q[0], q[1]))).collect();
        if p.len() < 3 {
            continue;
        }
        let mut keep = vec![0, p.len() - 1];
        let mut todo = vec![(0, p.len() - 1)];
        while let Some((a, b)) = todo.pop() {
            let ab = p[b] - p[a];
            let off = |i: usize| {
                let v = p[i] - p[a];
                let f = if ab.length_sq() > 0.0 { (v.dot(ab) / ab.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
                (v - ab * f).length()
            };
            let far = (a + 1..b).map(|i| (off(i), i)).max_by(|x, y| x.0.total_cmp(&y.0));
            if let Some((_, i)) = far.filter(|f| f.0 > TOLERANCE) {
                keep.push(i);
                todo.extend([(a, i), (i, b)]);
            }
        }
        keep.sort();
        for w in keep.windows(3) {
            let (a, mut i, b) = (w[0], w[1], w[2]);
            let (before, after) = (p[i] - p[a], p[b] - p[i]);
            if before.length() < 8.0 || after.length() < 8.0 {
                continue;
            }
            let dir = [before.normalized(), after.normalized()];
            if dir[0].dot(dir[1]) > 0.9 {
                continue;
            }
            // Bei runden Spitzen und Tälern zählt der wahre Scheitel.
            if before.y * after.y < 0.0 {
                let up = before.y < 0.0;
                i = (a..=b).min_by(|&x, &y| if up { p[x].y.total_cmp(&p[y].y) } else { p[y].y.total_cmp(&p[x].y) }).unwrap();
            }
            out.push(Feature { at: part[i], dir });
        }
    }
    out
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
        let Some(c) = s.shown(form).and_then(|c| c.bounds) else { continue };
        let (dx, dy) = s.offset(form);
        let c = [c[0] + dx, c[1] + dx, c[2] + dy, c[3] + dy];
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
    let bars = counts.iter().enumerate().map(|(i, &n)| Bar::new(b[2] + dy + (i as f64 + 0.5) * w, n as f64).width(w * 0.92)).collect();
    pui.bar_chart(BarChart::new(name, bars).id(id).color(color.gamma_multiply(0.85)));
}

/// Auswahl eines neuen Schritts, Grenzfrequenzen passend zur Abtastrate.
fn step_menu(ui: &mut Ui, rate: Option<f64>) -> Option<Step> {
    let mut pick = None;
    let mut all = Step::ALL.iter();
    for (k, (group, n)) in Step::GROUPS.iter().enumerate() {
        if k > 0 {
            ui.separator();
        }
        ui.label(RichText::new(*group).weak());
        for (name, s) in all.by_ref().take(*n) {
            if ui.button(*name).clicked() {
                pick = Some(s.tuned(rate));
            }
        }
    }
    pick
}

pub fn steps_ui(ui: &mut Ui, steps: &mut Vec<Step>, rate: Option<f64>) -> bool {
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
                        ZeroRef::Range(..) => "X-Bereich",
                        ZeroRef::Mean => "Mittelwert",
                        ZeroRef::Min => "Minimum",
                    };
                    kit::prop_w(ui, L, "Null ist", "", |ui| {
                        kit::combo(ui, ("null", i), pick(z), |ui| {
                            for o in [ZeroRef::FirstN(100), ZeroRef::Range(0.0, 1.0), ZeroRef::Mean, ZeroRef::Min] {
                                if ui.selectable_label(pick(z) == pick(&o), pick(&o)).clicked() {
                                    *z = o;
                                    changed = true;
                                }
                            }
                        });
                    });
                    match z {
                        ZeroRef::FirstN(n) => changed |= real(ui, "Anzahl", super::num(n).range(1..=100_000_000)),
                        ZeroRef::Range(a, b) => {
                            changed |= real(ui, "X von", super::num(a).speed(0.01).max_decimals(6));
                            changed |= real(ui, "X bis", super::num(b).speed(0.01).max_decimals(6));
                        }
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
        assert_eq!(super::super::fmt_time(t, 0.01), "12.12. 08:05:09,25");
        assert_eq!(super::super::fmt_time(3661.0, 1.0), "01:01:01");
        assert_eq!(fmt_num(1234.5), "1234,5");
        assert_eq!(fmt_num(1000.0), "1000");
    }
}
