//! Zustand des Diagramms für eine Auswertungsdatei: welche Kurven, wie vorverarbeitet, verschoben und auf welchen Achsen.
//! Dateien stehen hier als Nummer in der Liste der Auswertung, Spalten mit ihrem Namen.

use super::axes::{Key, OwnY, Place};
use super::bestfit::Fitted;
use super::{Chart, Form, Stack};
use crate::core::calc::Names;
use crate::core::doc::Document;
use crate::core::view::Axis;
use crate::dsp::{Step, ZeroRef};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Achse über Spaltennamen
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AxisName {
    Row,
    Col(String),
    Pair(String, String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CurveState {
    pub file: usize,
    pub column: String,
    pub visible: bool,
    pub steps: Vec<Step>,
    pub rate: Option<f64>,
    /// Verschiebung in X und Y, Faktor und Neigung
    pub place: [f64; 4],
    /// Anteil eines Best-Fits an `place`, die Kurve, auf die er legte, und die Abweichung danach
    pub fitted: Option<([f64; 4], String, f64)>,
    pub zeroed: Option<ZeroRef>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum KeyRef {
    /// Eigene Y-Achse einer Kurve, als Nummer in `curves`
    Curve(usize),
    /// Eigene X-Achse einer Datei
    File(usize),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AxisPlace {
    pub unit: Option<String>,
    pub key: Option<KeyRef>,
    pub k: f64,
    pub b: f64,
    pub home: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ChartState {
    pub form: String,
    pub stack: Option<String>,
    pub markers: bool,
    pub bins: usize,
    pub own_y: String,
    pub own_x: bool,
    /// X-Achse je Datei
    pub x: Vec<(usize, AxisName)>,
    pub curves: Vec<CurveState>,
    /// Dateien, deren Kurven ausgeblendet sind
    pub hidden: Vec<usize>,
    /// Dateien, die gemeinsam ausgewählt sind
    pub teams: Vec<Vec<usize>>,
    pub axes: Vec<AxisPlace>,
    /// Selbst gewählter Ausschnitt je Diagramm
    pub zoom: Vec<(String, [f64; 4])>,
}

fn form_name(f: Form) -> &'static str {
    match f {
        Form::Line => "Linie",
        Form::Scatter => "Punkte",
        Form::Bar => "Balken",
        Form::Histogram => "Histogramm",
        Form::Spectrum => "Spektrum",
    }
}

fn stack_name(s: Stack) -> &'static str {
    match s {
        Stack::Together => "Ein Bild",
        Stack::Unit => "Je Einheit",
        Stack::Column => "Je Spalte",
    }
}

fn own_name(o: OwnY) -> &'static str {
    match o {
        OwnY::Shared => "Gemeinsam",
        OwnY::Unit => "Je Einheit",
        OwnY::Curve => "Je Kurve",
    }
}

fn axis_name(names: &Names, x: Axis) -> Option<AxisName> {
    let name = |c| Some(names.keys[names.pos(c)?].clone());
    Some(match x {
        Axis::Row => AxisName::Row,
        Axis::Col(c) => AxisName::Col(name(c)?),
        Axis::Pair(a, b) => AxisName::Pair(name(a)?, name(b)?),
    })
}

fn axis_of(d: &Document, a: &AxisName) -> Option<Axis> {
    let names = Names::new(&d.view);
    let src = |n: &str| Some(d.view.col_src(names.find(n)?));
    Some(match a {
        AxisName::Row => Axis::Row,
        AxisName::Col(n) => Axis::Col(src(n)?),
        AxisName::Pair(a, b) => Axis::Pair(src(a)?, src(b)?),
    })
}

impl Chart {
    /// Hält den Zustand fest; `files` sind die Dokumente in der Reihenfolge der Auswertung.
    pub fn snapshot(&self, files: &[&Document]) -> ChartState {
        let at = |id: u64| files.iter().position(|d| d.id == id);
        let names: Vec<Names> = files.iter().map(|d| Names::new(&d.view)).collect();
        let mut curves = vec![];
        let mut ids = vec![];
        for s in &self.series {
            let Some(f) = at(s.doc) else { continue };
            let Some(c) = names[f].pos(s.col) else { continue };
            ids.push(s.id);
            curves.push(CurveState {
                file: f,
                column: names[f].keys[c].clone(),
                visible: s.visible,
                steps: s.steps.clone(),
                rate: s.rate,
                place: s.place(),
                fitted: s.fitted.as_ref().map(|f| (f.by, f.to.clone(), f.after)),
                zeroed: s.zeroed.clone(),
            });
        }
        let x = files.iter().enumerate().filter_map(|(f, d)| Some((f, axis_name(&names[f], *self.default_x.get(&d.id)?)?))).collect();
        let mut teams: HashMap<u64, Vec<usize>> = HashMap::new();
        for (doc, t) in &self.team {
            if let Some(f) = at(*doc) {
                teams.entry(*t).or_default().push(f);
            }
        }
        let mut teams: Vec<Vec<usize>> = teams.into_values().filter(|t| t.len() > 1).collect();
        teams.iter_mut().for_each(|t| t.sort());
        teams.sort();
        let key = |k: &Key| -> Option<(Option<String>, Option<KeyRef>)> {
            Some(match k {
                Key::Unit(u) => (Some(u.clone()), None),
                Key::Curve(id) => (None, Some(KeyRef::Curve(ids.iter().position(|i| i == id)?))),
                Key::File(id) => (None, Some(KeyRef::File(at(*id)?))),
            })
        };
        let mut axes = vec![];
        for (home, map) in [(false, &self.axes.places), (true, &self.axes.homes)] {
            for (k, p) in map {
                if let Some((unit, key)) = key(k) {
                    axes.push(AxisPlace { unit, key, k: p.k, b: p.b, home });
                }
            }
        }
        let zoom = if self.zoomed { self.seen.iter().map(|(k, b)| (k.clone(), *b)).collect() } else { vec![] };
        ChartState {
            form: form_name(self.form).into(),
            stack: self.stack.map(|s| stack_name(s).into()),
            markers: self.markers,
            bins: self.bins,
            own_y: own_name(self.axes.own_y).into(),
            own_x: self.axes.own_x,
            x,
            curves,
            hidden: self.hidden.iter().filter_map(|d| at(*d)).collect(),
            teams,
            axes,
            zoom,
        }
    }

    /// Setzt nur die X-Achse einer Datei, damit gefilterte Spalten mit ihr entstehen wie zuvor.
    pub fn preset_x(&mut self, docs: &[&Document], id: u64, st: &ChartState, file: usize) {
        self.refresh(docs);
        let Some(d) = docs.iter().copied().find(|d| d.id == id) else { return };
        if let Some(x) = st.x.iter().find(|(f, _)| *f == file).and_then(|(_, a)| axis_of(d, a)) {
            self.put_x(d, x);
        }
    }

    /// Stellt den Zustand wieder her. `files` folgt der Reihenfolge der Auswertung; fehlende Dateien sind `None`.
    /// Liefert, was sich nicht wiederfinden ließ.
    pub fn apply_state(&mut self, docs: &[&Document], files: &[Option<u64>], st: &ChartState) -> Vec<String> {
        let mut missing = vec![];
        for s in &st.curves {
            if let Some(id) = files.get(s.file).copied().flatten() {
                self.close_doc(id);
            }
        }
        self.refresh(docs);
        let doc = |f: usize| files.get(f).copied().flatten().and_then(|id| docs.iter().copied().find(|d| d.id == id));
        self.form = [Form::Line, Form::Scatter, Form::Bar, Form::Histogram, Form::Spectrum].into_iter().find(|f| form_name(*f) == st.form).unwrap_or(Form::Line);
        self.stack = st.stack.as_ref().and_then(|n| [Stack::Together, Stack::Unit, Stack::Column].into_iter().find(|s| stack_name(*s) == n));
        self.markers = st.markers;
        if st.bins > 0 {
            self.bins = st.bins;
        }
        self.axes.own_y = [OwnY::Shared, OwnY::Unit, OwnY::Curve].into_iter().find(|o| own_name(*o) == st.own_y).unwrap_or(OwnY::Shared);
        self.axes.own_x = st.own_x;
        for t in &st.teams {
            let team = self.next_id;
            self.next_id += 1;
            for id in t.iter().filter_map(|f| files.get(*f).copied().flatten()) {
                self.team.insert(id, team);
            }
        }
        for (f, a) in &st.x {
            let Some(d) = doc(*f) else { continue };
            match axis_of(d, a) {
                Some(x) => self.put_x(d, x),
                None => missing.push(format!("X-Achse von {}", d.name)),
            }
        }
        let mut ids = vec![None; st.curves.len()];
        for (k, c) in st.curves.iter().enumerate() {
            let Some(d) = doc(c.file) else { continue };
            let Some(col) = self.names.get(&d.id).and_then(|n| n.names.find(&c.column)) else {
                missing.push(format!("„{}“ in {}", c.column, d.name));
                continue;
            };
            let key = self.names[&d.id].names.keys[col].clone();
            let src = d.view.col_src(col);
            self.add(docs, d, col, &key);
            let Some(s) = self.series.iter_mut().find(|s| s.doc == d.id && s.col == src) else { continue };
            s.visible = c.visible;
            s.steps = c.steps.clone();
            s.rate = c.rate;
            s.set_place(c.place);
            s.fitted = c.fitted.as_ref().map(|(by, to, after)| Fitted { by: *by, to: to.clone(), after: *after });
            s.zeroed = c.zeroed.clone();
            s.stale = true;
            ids[k] = Some(s.id);
        }
        for f in &st.hidden {
            if let Some(id) = files.get(*f).copied().flatten() {
                self.hidden.insert(id);
            }
        }
        for a in &st.axes {
            let key = match (&a.unit, a.key) {
                (Some(u), _) => Some(Key::Unit(u.clone())),
                (None, Some(KeyRef::Curve(k))) => ids.get(k).copied().flatten().map(Key::Curve),
                (None, Some(KeyRef::File(f))) => files.get(f).copied().flatten().map(Key::File),
                (None, None) => None,
            };
            if let Some(key) = key {
                let map = if a.home { &mut self.axes.homes } else { &mut self.axes.places };
                map.insert(key, Place { k: a.k, b: a.b });
            }
        }
        self.selected = self.series.first().map(|s| s.id);
        self.paused = false;
        if st.zoom.is_empty() {
            self.fit = true;
        } else {
            self.seen = st.zoom.iter().cloned().collect();
            (self.zoomed, self.fit, self.adapt, self.refit_y) = (true, false, false, false);
            self.added.clear();
        }
        missing
    }
}
