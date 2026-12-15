//! Anwendungsrahmen: Dateien, Werkzeugleisten, Dialoge, Hintergrundaufgaben.

use super::chart::{Chart, Erase, MeasureOpts, Request, SnapOpts};
use super::gpu::Renderer;
use super::import::{self, Import, Profile, ReadAs};
use super::link::{Done, Link};
use super::monitor::Monitor;
use super::report::{self, Report};
use super::source::{self as files, Build, Choice};
use super::study::{Act, Inspect, Tab, Trials};
use super::surface::Surface;
use super::table::{self, Action, TableState};
use super::{icons, kit};
use crate::core::calc::{self, Names, Results};
use crate::core::detect::Enc;
use crate::core::doc::Document;
use crate::core::job::{Job, Poll, heavy};
use crate::core::save::{self, SaveOpts};
use crate::core::source::{self, CANCELLED, Origin, Probe, binary, size_text};
use crate::core::view::{Axis, ColSrc, ColType, Data, Invalid, Rule};
use crate::dsp::{self, Step};
use crate::update::Updater;
use eframe::egui::{self, Align, Color32, Context, Key, KeyboardShortcut, Layout, Modifiers, RichText, Ui};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Table,
    Chart,
    Heatmap,
    Solid,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    recent: Vec<PathBuf>,
    auto_update: bool,
    /// Neue berechnete Spalten ans Ende statt neben die Ausgangsspalte
    at_end: bool,
    /// Gemerkte Einleseeinstellungen je Aufbau
    profiles: HashMap<String, Profile>,
    /// Woran Kurven beim Verschieben einrasten
    snap: SnapOpts,
    /// Was beim Messen gezeichnet wird
    measure: MeasureOpts,
    spectrum: crate::dsp::SpecOpts,
    /// Aufbau von Binärdateien je Endung
    layouts: HashMap<String, binary::Layout>,
    /// Benannte Vorlagen dafür
    templates: BTreeMap<String, binary::Layout>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            recent: vec![],
            auto_update: true,
            at_end: false,
            profiles: HashMap::new(),
            snap: SnapOpts::default(),
            measure: MeasureOpts::default(),
            spectrum: Default::default(),
            layouts: HashMap::new(),
            templates: BTreeMap::new(),
        }
    }
}

struct Open {
    doc: Document,
    table: TableState,
    surface: Option<Surface>,
    /// Aufbau der Datei, sobald sie gelesen ist
    signature: Option<String>,
    /// Spaltentypen, die nach dem Einlesen zu setzen sind
    types: Option<Vec<(String, ColType)>>,
    /// Ebenso die Einheiten
    units: Option<Vec<(String, String)>>,
    invalid: Option<Vec<(Invalid, Vec<String>)>>,
    calc: Option<(u64, Job<Option<Results>>)>,
    /// Stand, dessen Formeln auf Wunsch nicht gerechnet werden
    calc_off: Option<u64>,
    /// Gerade geöffnet: übernimmt, was für Dateien mit gleichem Kopf gilt, sobald sie gelesen ist.
    fresh: bool,
}

impl Open {
    fn new(doc: Document) -> Self {
        Self {
            doc,
            table: TableState::default(),
            surface: None,
            signature: None,
            types: None,
            units: None,
            invalid: None,
            calc: None,
            calc_off: None,
            fresh: true,
        }
    }
}

/// Ergebnis beim Öffnen: ein Dokument oder eine Rückfrage
enum Opened {
    Doc(Box<Document>),
    Choose(source::Kind, Vec<source::Part>),
    Layout,
}

struct SaveDone {
    doc: u64,
    path: PathBuf,
    /// Zum Originalpfad gespeichert: Datei danach neu öffnen
    reopen: bool,
    rev: u64,
    order: Vec<ColSrc>,
    result: Result<Option<PathBuf>, String>,
}

struct ExportDialog {
    doc: u64,
    opts: SaveOpts,
    all_rows: bool,
    rows: (u64, u64),
    all_cols: bool,
    cols: (usize, usize),
}

/// Wohin eine berechnete Spalte kommt
#[derive(Clone, Copy, PartialEq, Debug)]
enum Place {
    Beside,
    End,
    Replace,
}

impl Place {
    /// Neue Spalten landen dort, wo zuletzt eine angelegt wurde.
    fn fresh(at_end: bool) -> Self {
        if at_end { Place::End } else { Place::Beside }
    }

    /// Stelle der neuen Spalte; `col` ist die Ausgangsspalte. Fehlt sie, bleibt nur das Ende.
    fn index(self, col: Option<usize>, n: usize) -> usize {
        match (self, col) {
            (Place::Beside, Some(c)) => c + 1,
            (Place::Replace, Some(c)) => c,
            _ => n,
        }
    }

    fn ui(&mut self, ui: &mut Ui, name: &str, replace: &str) {
        for (p, t) in [
            (Place::Beside, format!("Neue Spalte rechts neben „{name}“")),
            (Place::End, "Neue Spalte ganz rechts am Ende".to_owned()),
            (Place::Replace, replace.to_owned()),
        ] {
            kit::row(ui, |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                ui.radio_value(self, p, t)
            });
        }
    }
}

struct FormulaDialog {
    doc: u64,
    col: usize,
    text: String,
    name: String,
    place: Place,
    /// Dateien, in denen die Spalte entsteht
    files: HashSet<u64>,
    error: Option<String>,
}

struct FilterDialog {
    doc: u64,
    col: usize,
    steps: Vec<Step>,
    rate: Option<f64>,
    place: Place,
    /// Dateien, in denen die Spalte entsteht
    files: HashSet<u64>,
    error: Option<String>,
}

/// Spalte, die für alle Dateien mit gleichem Kopf angelegt wurde. Neue Dateien mit diesem Kopf bekommen sie auch.
#[derive(Clone)]
struct Shared {
    /// Ausgangsspalte
    key: String,
    files: HashSet<u64>,
    what: Redo,
}

#[derive(Clone)]
enum Redo {
    Formula { text: String, name: String, place: Place },
    Filter { steps: Vec<Step>, rate: Option<f64>, place: Place },
}

/// Läuft im Hintergrund und wird als Spalte eingesetzt.
struct Computing {
    doc: u64,
    rev: u64,
    at: usize,
    replace: bool,
    name: String,
    unit: String,
    /// Wie die Spalte entsteht, fürs Protokoll
    note: String,
    job: Job<Option<Result<Vec<f64>, String>>>,
}

/// Formelzeile über der Tabelle
#[derive(Default)]
struct FormulaBar {
    at: (u64, u64, usize),
    text: String,
    editing: bool,
}

#[derive(Default)]
struct FindBar {
    open: bool,
    focus: bool,
    text: String,
    replace: String,
    case: bool,
    whole: bool,
    only_col: bool,
    job: Option<(u64, Job<Option<(u64, usize)>>)>,
    wrapped: bool,
}

enum Confirm {
    CloseDoc(u64),
    CloseAll,
    Quit,
    Restart,
    Reparse(ReadAs),
}

pub struct App {
    open: Vec<Open>,
    active: u64,
    mode: Mode,
    chart: Chart,
    split: bool,
    gpu: Option<(u64, Renderer)>,
    settings: Settings,
    updater: Updater,
    monitor: Monitor,
    col_filter: String,

    opening: Vec<Job<(PathBuf, Result<Opened, String>)>>,
    /// Offene Rückfragen, die vorderste zuerst
    choices: Vec<Choice>,
    builds: Vec<Build>,
    saving: Option<Job<SaveDone>>,
    computing: Vec<Computing>,
    leftovers: Vec<PathBuf>,

    export: Option<ExportDialog>,
    formula: Option<FormulaDialog>,
    filter: Option<FilterDialog>,
    link: Option<Link>,
    /// Einleseeinstellungen dieser Sitzung: Datei, Aufbau, Einstellungen. Die jüngsten stehen hinten.
    reads: Vec<(u64, String, Profile)>,
    shared: Vec<Shared>,
    inspect: Option<Inspect>,
    trials: Option<Trials>,
    report: Option<Report>,
    bar: FormulaBar,
    import: Option<Import>,
    find: FindBar,
    confirm: Option<Confirm>,
    about: bool,
    quit: bool,
    /// Dateien, die noch gespeichert und danach geschlossen werden
    closing: Vec<u64>,
    /// Löschungen aus dem Diagramm: Dateien und ihr Stand danach. Sie gehen gemeinsam zurück.
    erased: Vec<Vec<(u64, u64)>>,
    toast: Option<(String, bool, Instant)>,
    shots: (mpsc::Sender<Arc<egui::ColorImage>>, mpsc::Receiver<Arc<egui::ColorImage>>),
    budget: usize,
    /// Nur für automatische Bildschirmfotos (`--foto`)
    script: Option<Script>,
}

/// Abstand um Diagramme; rechts ist Platz für die letzte Achsenzahl.
const AROUND: egui::Margin = egui::Margin { left: 8, right: 22, top: 8, bottom: 4 };
const VIEWS_H: f32 = 32.0;
const TABS_H: f32 = 28.0;

const SUMMARIES: [(&str, &str); 9] = [
    ("SUMME", "Summe"),
    ("MITTELWERT", "Mittelwert"),
    ("MIN", "Minimum"),
    ("MAX", "Maximum"),
    ("SPANNE", "Spanne"),
    ("MEDIAN", "Median"),
    ("STABW", "Standardabweichung"),
    ("EFFEKTIVWERT", "Effektivwert"),
    ("ANZAHL", "Anzahl"),
];

pub struct Script {
    pub out: PathBuf,
    pub mode: String,
    pub frames: u32,
    /// Wird erst später geöffnet
    pub later: Option<PathBuf>,
}

pub(super) fn delim_name(d: u8) -> &'static str {
    match d {
        b';' => "Semikolon ;",
        b',' => "Komma ,",
        b'\t' => "Tabulator",
        b'|' => "Senkrechter Strich |",
        b' ' => "Leerzeichen",
        _ => "Eigenes",
    }
}

pub(super) fn delim_combo(ui: &mut Ui, id: &str, d: &mut u8) {
    kit::combo(ui, id, delim_name(*d), |ui| {
        for x in crate::core::detect::DELIMS {
            ui.selectable_value(d, x, delim_name(x));
        }
    });
}

pub(super) fn decimal_combo(ui: &mut Ui, id: &str, d: &mut u8) {
    let name = |d| if d == b',' { "Komma 1,5" } else { "Punkt 1.5" };
    kit::combo(ui, id, name(*d), |ui| {
        ui.selectable_value(d, b',', name(b','));
        ui.selectable_value(d, b'.', name(b'.'));
    });
}

pub(super) fn enc_combo(ui: &mut Ui, id: &str, e: &mut Enc) {
    let name = |e| if e == Enc::Utf8 { "UTF-8" } else { "ANSI (Windows-1252)" };
    kit::combo(ui, id, name(*e), |ui| {
        for x in [Enc::Utf8, Enc::Cp1252] {
            ui.selectable_value(e, x, name(x));
        }
    });
}

pub(super) fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut o = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            o.push('.');
        }
        o.push(c);
    }
    o
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, files: Vec<PathBuf>, script: Option<Script>) -> Self {
        kit::style(&cc.egui_ctx);
        let settings: Settings = cc.storage.and_then(|s| eframe::get_value(s, "einstellungen")).unwrap_or_default();
        let mut app = Self::with(settings, script);
        if app.settings.auto_update && app.script.is_none() {
            app.updater.check();
        }
        for f in files {
            app.open_path(&f);
        }
        app
    }

    fn with(settings: Settings, script: Option<Script>) -> Self {
        let mut sys = sysinfo::System::new().ok();
        let total = sys.as_mut().map_or(16_000_000_000, |s| {
            s.refresh_memory();
            s.total_memory()
        });
        // Übersicht braucht 12 Byte je Zelle: höchstens rund 1,5 % des Arbeitsspeichers.
        let budget = (total / 1000) as usize;
        let mut chart = Chart::default();
        chart.snap = settings.snap.clone();
        chart.measure = settings.measure.clone();
        chart.spec = crate::dsp::SpecOpts { band: None, part: None, ..settings.spectrum.clone() };
        Self {
            open: vec![],
            active: 0,
            mode: Mode::Table,
            chart,
            monitor: Monitor::default(),
            split: false,
            gpu: None,
            updater: Updater::default(),
            settings,
            col_filter: String::new(),
            opening: vec![],
            choices: vec![],
            builds: vec![],
            saving: None,
            computing: vec![],
            leftovers: vec![],
            export: None,
            formula: None,
            filter: None,
            link: None,
            reads: vec![],
            shared: vec![],
            inspect: None,
            trials: None,
            report: None,
            bar: FormulaBar::default(),
            import: None,
            find: FindBar::default(),
            confirm: None,
            about: false,
            quit: false,
            closing: vec![],
            erased: vec![],
            toast: None,
            shots: mpsc::channel(),
            budget: budget.clamp(8_000_000, 64_000_000),
            script,
        }
    }

    fn say(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), false, Instant::now()));
    }

    fn fail(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), true, Instant::now()));
    }

    fn pos(&self, id: u64) -> Option<usize> {
        self.open.iter().position(|o| o.doc.id == id)
    }

    fn open_path(&mut self, p: &Path) {
        let p = std::path::absolute(p).unwrap_or_else(|_| p.to_owned());
        // Aus Mappen und Archiven lassen sich weitere Teile öffnen.
        let whole = |o: &Option<Origin>| !matches!(o, Some(Origin::Part { label: true, .. }));
        if let Some(o) = self.open.iter().find(|o| o.doc.path == p && whole(&o.doc.origin)) {
            self.active = o.doc.id;
            return;
        }
        let known = self.settings.layouts.get(&files::extension(&p)).cloned();
        self.opening.push(Job::spawn(format!("Öffne {}", p.display()), move |j| {
            let go = || {
                Ok(match source::probe(&p, j)? {
                    Probe::Text => Opened::Doc(Box::new(Document::open(&p).map_err(|e| e.to_string())?)),
                    Probe::Ready(o) => Opened::Doc(Box::new(heavy(|| source::open(&p, &o, j))?)),
                    Probe::Choose(k, l) => Opened::Choose(k, l),
                    Probe::Layout => {
                        let len = std::fs::metadata(&p).map_or(0, |m| m.len());
                        match known.filter(|l| l.check(len).is_ok() && l.fit(len).rest == 0) {
                            Some(l) => Opened::Doc(Box::new(heavy(|| source::open(&p, &Origin::Binary(l), j))?)),
                            None => Opened::Layout,
                        }
                    }
                })
            };
            let r = go();
            (p, r)
        }));
    }

    fn open_origin(&mut self, p: PathBuf, origin: Origin) {
        if let Some(o) = self.open.iter().find(|o| o.doc.path == p && o.doc.origin.as_ref() == Some(&origin)) {
            self.active = o.doc.id;
            return;
        }
        self.opening.push(Job::spawn(format!("Öffne {}", p.display()), move |j| {
            let d = heavy(|| source::open(&p, &origin, j)).map(|d| Opened::Doc(Box::new(d)));
            (p, d)
        }));
    }

    /// Öffnet das Fenster für den Aufbau: für eine offene Binärdatei zum Ändern, sonst zum Anlegen.
    fn open_build(&mut self, i: usize) {
        let d = &self.open[i].doc;
        let (layout, replaces) = match &d.origin {
            Some(Origin::Binary(l)) => (Some(l.clone()), Some(d.id)),
            _ => (None, None),
        };
        self.builds.insert(0, Build::new(d.path.clone(), layout, replaces));
    }

    fn pick_binary(&mut self) {
        for f in rfd::FileDialog::new().add_filter("Alle Dateien", &["*"]).pick_files().unwrap_or_default() {
            let known = self.settings.layouts.get(&files::extension(&f)).cloned();
            self.builds.push(Build::new(f, known, None));
        }
    }

    fn open_dialog(&mut self) {
        let mut d = rfd::FileDialog::new()
            .add_filter("Messdaten", &[&source::TEXT_EXT[..], &source::OTHER_EXT[..]].concat())
            .add_filter("CSV und Text", &source::TEXT_EXT)
            .add_filter("Alle Dateien", &["*"]);
        if let Some(dir) = self.pos(self.active).and_then(|i| self.open[i].doc.path.parent()) {
            d = d.set_directory(dir);
        }
        for f in d.pick_files().unwrap_or_default() {
            self.open_path(&f);
        }
    }

    fn close(&mut self, id: u64) {
        let Some(i) = self.pos(id) else { return };
        self.open.remove(i);
        self.chart.close_doc(id);
        if self.gpu.as_ref().is_some_and(|g| g.0 == id) {
            self.gpu = None;
        }
        if self.active == id {
            self.active = self.open.get(i.min(self.open.len().saturating_sub(1))).map_or(0, |o| o.doc.id);
        }
    }

    fn request_close(&mut self, id: u64) {
        match self.pos(id) {
            Some(i) if self.open[i].doc.dirty() => self.confirm = Some(Confirm::CloseDoc(id)),
            _ => self.close(id),
        }
    }

    /// `adopt`: Der Reiter gehört danach zur gespeicherten Datei.
    fn start_save(&mut self, i: usize, path: PathBuf, opts: SaveOpts, adopt: bool) {
        let d = &self.open[i].doc;
        if self.saving.is_some() || !d.ready() {
            self.fail("Bitte warte, bis die laufende Aufgabe fertig ist.");
            return;
        }
        if d.calc_pending() {
            self.open[i].calc_off = None;
            self.fail("Die Formeln werden noch gerechnet. Bitte gleich noch einmal speichern.");
            return;
        }
        let (v, id, rev) = (d.view.clone(), d.id, d.revision);
        let plain = opts.rows.is_none() && opts.cols.is_none() && opts.step == 1 && opts.meta;
        let reopen = path == d.path || adopt;
        if path == d.path && d.origin.is_some() {
            self.fail("Die ursprüngliche Datei bleibt erhalten. Speichere unter einem anderen Namen.");
            return;
        }
        if !plain && reopen {
            self.fail("Ein Ausschnitt kann das geöffnete Original nicht überschreiben. Wähle einen anderen Namen.");
            return;
        }
        if self.open.iter().any(|o| o.doc.id != id && o.doc.path == path) {
            self.fail("Die Zieldatei ist in einem anderen Reiter geöffnet. Schließe sie zuerst.");
            return;
        }
        let order = (0..v.n_cols()).map(|c| v.col_src(c)).collect();
        self.saving = Some(Job::spawn("Speichern", move |p| {
            let result = save::save(&v, &path, &opts, p).map_err(|e| e.to_string());
            SaveDone { doc: id, path, reopen, rev, order, result }
        }));
    }

    fn request_close_all(&mut self) {
        if self.open.iter().any(|o| o.doc.dirty()) {
            self.confirm = Some(Confirm::CloseAll);
        } else {
            self.close_all();
        }
    }

    fn close_all(&mut self) {
        for id in self.open.iter().map(|o| o.doc.id).collect::<Vec<_>>() {
            self.close(id);
        }
    }

    /// Speichert und schließt eine Datei nach der anderen. Geht etwas schief, bleibt der Rest offen.
    fn go_on_closing(&mut self) {
        while let (Some(&id), None) = (self.closing.first(), &self.saving) {
            let Some(i) = self.pos(id) else {
                self.closing.remove(0);
                continue;
            };
            let d = &self.open[i].doc;
            if !d.dirty() {
                self.close(id);
                continue;
            }
            if !d.ready() || d.calc_pending() && self.open[i].calc.is_some() {
                return; // Das Ergebnis der Formeln gehört mit in die Datei.
            }
            self.active = id;
            self.save_doc(i);
            if self.saving.is_none() {
                // Kein Name gewählt oder nicht möglich; die Meldung dazu steht schon da.
                self.closing.clear();
            }
        }
    }

    fn save_active(&mut self) {
        if let Some(i) = self.pos(self.active) {
            self.save_doc(i);
        }
    }

    fn save_doc(&mut self, i: usize) {
        let d = &self.open[i].doc;
        if d.origin.is_some() {
            let dir = d.path.parent().unwrap_or(Path::new(""));
            let dlg = rfd::FileDialog::new().add_filter("CSV", &source::TEXT_EXT).set_directory(dir).set_file_name(files::csv_name(&d.name));
            if let Some(p) = dlg.save_file() {
                let o = SaveOpts::like(&d.view);
                self.start_save(i, p, o, true);
            }
        } else if d.dirty() {
            let (p, o) = (d.path.clone(), SaveOpts::like(&d.view));
            self.start_save(i, p, o, true);
        }
    }

    // ---- Hintergrundaufgaben ---------------------------------------------------------

    fn poll(&mut self, ctx: &Context) {
        let mut opening = std::mem::take(&mut self.opening);
        opening.retain(|j| match j.poll() {
            Poll::Pending => true,
            Poll::Failed => {
                self.fail("Die Datei konnte nicht geöffnet werden.");
                false
            }
            Poll::Ready((p, Ok(Opened::Choose(k, l)))) => {
                self.choices.push(Choice::new(p, k, l));
                false
            }
            Poll::Ready((p, Ok(Opened::Layout))) => {
                let known = self.settings.layouts.get(&files::extension(&p)).cloned();
                self.builds.push(Build::new(p, known, None));
                false
            }
            Poll::Ready((_, Err(e))) if e == CANCELLED => false,
            Poll::Ready((p, Ok(Opened::Doc(doc)))) => {
                if !doc.notes.is_empty() {
                    self.say(doc.notes.join(" "));
                }
                self.active = doc.id;
                self.settings.recent.retain(|r| *r != p);
                self.settings.recent.insert(0, p);
                self.settings.recent.truncate(12);
                self.open.push(Open::new(*doc));
                false
            }
            Poll::Ready((p, Err(e))) => {
                self.settings.recent.retain(|r| *r != p);
                self.fail(format!("{} lässt sich nicht öffnen: {e}", p.display()));
                false
            }
        });
        self.opening = opening;

        match self.saving.as_ref().map(Job::poll) {
            Some(Poll::Ready(s)) => {
                self.saving = None;
                self.saved(s);
            }
            Some(Poll::Failed) => {
                self.saving = None;
                self.closing.clear();
                self.fail("Speichern ist fehlgeschlagen. Das Original ist unverändert.");
            }
            _ => {}
        }
        self.go_on_closing();
        for c in std::mem::take(&mut self.computing) {
            let v = match c.job.poll() {
                Poll::Pending => {
                    self.computing.push(c);
                    continue;
                }
                Poll::Failed => {
                    self.fail("Berechnung ist fehlgeschlagen.");
                    continue;
                }
                Poll::Ready(v) => v,
            };
            let Some(i) = self.pos(c.doc) else { continue };
            let file = self.open[i].doc.name.clone();
            match v {
                Some(Err(e)) => self.fail(format!("{file}: {e}")),
                Some(Ok(v)) if self.open[i].doc.revision == c.rev => {
                    self.open[i].doc.put_column(c.at, c.replace, &c.name, &c.unit, Some(&v));
                    self.open[i].doc.note_last(1, &c.note);
                    if !c.replace {
                        let t = &mut self.open[i].table;
                        t.go_to((t.cursor.0, c.at));
                    }
                    self.say(format!("Spalte „{}“ berechnet.", c.name));
                }
                _ => self.fail(format!("{file} wurde währenddessen geändert. Bitte erneut berechnen.")),
            }
        }
        let found = self.find.job.as_ref().map(|(id, j)| (*id, j.poll()));
        match found {
            Some((id, Poll::Ready(hit))) => {
                self.find.job = None;
                match (hit, self.pos(id)) {
                    (Some(c), Some(i)) => {
                        self.open[i].table.go_to(c);
                        self.mode = Mode::Table;
                        if std::mem::take(&mut self.find.wrapped) {
                            self.say("Suche am Dateianfang fortgesetzt.");
                        }
                    }
                    (None, Some(i)) if !self.find.wrapped => {
                        self.find.wrapped = true;
                        self.start_find(i, (0, 0));
                    }
                    _ => {
                        self.find.wrapped = false;
                        self.say(format!("„{}“ kommt nicht vor.", self.find.text));
                    }
                }
            }
            Some((_, Poll::Failed)) => self.find.job = None,
            _ => {}
        }
        let first = self.open.iter().filter(|o| o.doc.ready() && o.signature.is_none());
        let mut found: HashMap<u64, ReadAs> = first.filter_map(|o| Some((o.doc.id, self.read_for(&o.doc)?))).collect();
        for o in &mut self.open {
            if !o.doc.ready() {
                continue;
            }
            o.doc.index_job = None;
            if o.signature.is_none() {
                let sig = import::signature(&o.doc);
                if let Some(r) = found.remove(&o.doc.id) {
                    o.doc.set_format(r.format_for(&o.doc.view.fmt));
                    o.types = Some(r.types);
                    o.units = Some(r.units);
                    o.invalid = Some(r.invalid);
                }
                o.signature = Some(sig);
                if !o.doc.ready() {
                    continue;
                }
            }
            if let Some(list) = o.types.take() {
                let (names, d) = (Names::new(&o.doc.view), &mut o.doc);
                let old: Vec<_> = d.view.types.keys().map(|c| (*c, None)).collect();
                let new: Vec<_> = list.into_iter().filter_map(|(n, t)| Some((d.view.col_src(names.find(&n)?), Some(t)))).collect();
                if !old.is_empty() || !new.is_empty() {
                    d.set_types(old.into_iter().chain(new));
                }
                self.chart.reparsed(&o.doc);
                o.surface = None;
            }
            if let Some(list) = o.units.take() {
                let (names, d) = (Names::new(&o.doc.view), &mut o.doc);
                let list: Vec<_> = list.into_iter().filter_map(|(n, u)| Some((d.view.col_src(names.find(&n)?), u))).collect();
                d.set_units(list);
            }
            if let Some(list) = o.invalid.take() {
                let (names, d) = (Names::new(&o.doc.view), &mut o.doc);
                let cols = |l: Vec<String>| l.iter().filter_map(|n| Some(d.view.col_src(names.find(n)?))).collect();
                let list: Vec<_> = list.into_iter().map(|(r, l)| (r, cols(l))).collect();
                let old = d.view.invalid.clone();
                d.set_invalid(list);
                // Ohne die Ausreißer passt der Maßstab meist nicht mehr.
                if !Arc::ptr_eq(&old, &d.view.invalid) {
                    self.chart.reparsed(&o.doc);
                }
            }
            // Formeln folgen jeder Änderung.
            if let Some((rev, j)) = &o.calc {
                match j.poll() {
                    Poll::Pending if *rev == o.doc.revision => {}
                    Poll::Ready(Some(r)) => {
                        o.doc.apply_results(*rev, r);
                        o.calc = None;
                    }
                    _ => o.calc = None,
                }
            }
            if o.doc.calc_pending() && o.calc.is_none() && o.calc_off != Some(o.doc.revision) {
                let v = o.doc.view.clone();
                o.calc = Some((o.doc.revision, Job::spawn("Formeln", move |p| heavy(|| calc::run(v, p)))));
            }
        }
        let fresh = self.open.iter().position(|o| o.fresh && o.signature.is_some() && o.types.is_none() && o.units.is_none() && o.invalid.is_none() && o.doc.ready());
        if let Some(i) = fresh {
            self.open[i].fresh = false;
            self.adopt(i);
        }
        // Sicherungen, die beim Speichern noch gesperrt waren
        self.leftovers.retain(|p| p.exists() && std::fs::remove_file(p).is_err());
        self.updater.poll();

        while let Ok(img) = self.shots.1.try_recv() {
            self.export_image(&img, ctx.pixels_per_point());
        }
        let busy = !self.opening.is_empty()
            || self.saving.is_some()
            || !self.closing.is_empty()
            || !self.computing.is_empty()
            || self.find.job.is_some()
            || self.chart.busy()
            || self.chart.measuring()
            || self.updater.busy()
            || self.open.iter().any(|o| !o.doc.ready() || o.calc.is_some());
        if busy {
            ctx.request_repaint_after(Duration::from_millis(30));
        } else if !self.leftovers.is_empty() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    /// Einleseeinstellungen für eine neu geöffnete Datei: aus dieser Sitzung, wenn eine Datei gleichen Aufbaus so gelesen
    /// wurde, sonst gemerkte.
    fn read_for(&self, d: &Document) -> Option<ReadAs> {
        let sig = import::signature(d);
        if let Some(p) = self.reads.iter().rev().find(|r| r.1 == sig) {
            return Some(p.2.read_as(d.id));
        }
        // Wurde die Kopfzeile erst von Hand gefunden, hilft der Vergleich ihrer Namen.
        let like = |a: &Document| {
            let Some(h) = a.view.fmt.header_row.filter(|h| *h < d.view.n_rows()) else { return false };
            let names: Vec<String> = (0..a.view.n_cols()).map(|c| a.view.cell(h, c).trim().to_owned()).filter(|n| !n.is_empty()).collect();
            let hits = names.iter().filter(|n| (0..d.view.n_cols()).any(|c| d.view.cell(h, c).trim() == n.as_str())).count();
            names.len() >= 2 && hits * 5 >= names.len() * 4
        };
        for (src, _, p) in self.reads.iter().rev() {
            if let Some(a) = self.open.iter().map(|o| &o.doc).find(|a| a.id == *src && a.id != d.id && a.ready()) {
                if like(a) {
                    return Some(p.read_as(d.id));
                }
            }
        }
        self.settings.profiles.get(&sig).map(|p| p.read_as(d.id))
    }

    /// Eine neu gelesene Datei bekommt die Spalten und die Kurven der Dateien mit gleichem Kopf.
    fn adopt(&mut self, i: usize) {
        let id = self.open[i].doc.id;
        let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
        self.chart.refresh(&docs);
        let peers: Vec<u64> = self.chart.peers(id).into_iter().filter(|p| *p != id).collect();
        if peers.is_empty() {
            return;
        }
        let mut made = 0;
        let mut failed = vec![];
        for k in 0..self.shared.len() {
            let s = self.shared[k].clone();
            if !s.files.iter().any(|f| peers.contains(f)) {
                continue;
            }
            let Some(i) = self.pos(id) else { return };
            let v = &self.open[i].doc.view;
            let at = Names::new(v).find(&s.key);
            let exists = |n: &str| (0..v.n_cols()).any(|c| v.col_name(c) == n);
            let r = match s.what {
                Redo::Formula { text, name, place } => {
                    if (place == Place::Replace && at.is_none()) || (place != Place::Replace && exists(&name)) {
                        continue;
                    }
                    let f = FormulaDialog { doc: id, col: at.unwrap_or(0), text, name, place, files: HashSet::from([id]), error: None };
                    self.add_formula(&f).map(|_| ())
                }
                Redo::Filter { steps, rate, place } => {
                    let Some(at) = at else { continue };
                    if place != Place::Replace && exists(&format!("{} (gefiltert)", v.col_name(at))) {
                        continue;
                    }
                    let f = FilterDialog { doc: id, col: at, steps, rate, place, files: HashSet::from([id]), error: None };
                    self.run_filter(&f);
                    Ok(())
                }
            };
            match r {
                Ok(()) => {
                    made += 1;
                    self.shared[k].files.insert(id);
                }
                Err(e) => failed.push(e),
            }
        }
        // Kurven wie in der gewählten Datei, sonst wie in einer anderen gezeichneten mit gleichem Kopf
        let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
        let drawn = |p: &u64| self.chart.series.iter().any(|s| s.doc == *p);
        let from = peers.iter().find(|p| **p == self.active && drawn(p)).or(peers.iter().find(|p| drawn(p))).copied();
        // Schon gezeichnet, etwa gleich beim Öffnen mehrerer Dateien: Dann ändert sich nichts.
        let from = from.filter(|_| !drawn(&id));
        if let Some(from) = from {
            self.chart.join(&docs, from, id);
        }
        let name = self.open.iter().find(|o| o.doc.id == id).map_or(String::new(), |o| o.doc.name.clone());
        if !failed.is_empty() {
            self.fail(format!("{name}: {}", failed.join(", ")));
        } else if made > 0 || from.is_some() {
            let cols = match made {
                0 => String::new(),
                1 => ", eine berechnete Spalte".into(),
                n => format!(", {n} berechnete Spalten"),
            };
            let curves = if from.is_some() { " und Kurven" } else { "" };
            self.say(format!("{name} übernimmt Einstellungen{cols}{curves} der Dateien mit gleichem Kopf."));
        }
    }

    fn saved(&mut self, s: SaveDone) {
        let name = s.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if s.result.is_err() {
            self.closing.clear();
        } else if let (true, true, Some(i)) = (self.closing.first() == Some(&s.doc), s.reopen, self.pos(s.doc)) {
            // Wer schließen will, braucht die gespeicherte Datei nicht neu geöffnet.
            if self.open[i].doc.revision == s.rev {
                self.close(s.doc);
            }
        }
        match s.result {
            Err(e) if e == "Abgebrochen" => self.say("Speichern abgebrochen. Die vorhandene Datei ist unverändert."),
            Err(e) => self.fail(format!("Speichern fehlgeschlagen: {e}. Das Original ist unverändert.")),
            Ok(left) => {
                self.leftovers.extend(left);
                self.say(format!("{name} gespeichert."));
                if !s.reopen {
                    return;
                }
                let Some(i) = self.pos(s.doc) else { return };
                // Eine geladene Datei braucht nach dem Speichern kein neues Öffnen; so bleiben Formeln aktiv.
                let v = &self.open[i].doc.view;
                let formulas = !v.calcs.is_empty();
                if formulas && matches!(*v.data, Data::Owned(_)) {
                    let d = &mut self.open[i].doc;
                    d.mark_saved(s.rev);
                    if d.origin.take().is_some() {
                        (d.path, d.name) = (s.path.clone(), name.clone());
                    }
                    self.say(format!("{name} gespeichert. In der Datei stehen die Ergebnisse, die Formeln bleiben bis zum Schließen aktiv."));
                    return;
                }
                if formulas {
                    self.say(format!("{name} gespeichert. Die Formeln wurden dabei zu festen Werten."));
                }
                let fmt = self.open[i].doc.view.fmt.clone();
                let types = self.open[i].doc.view.types.clone();
                let units = self.open[i].doc.view.units.clone();
                let invalid = self.open[i].doc.view.invalid.list();
                match Document::open(&s.path) {
                    Ok(mut d) => {
                        d.set_format(fmt);
                        let pos = |c: &ColSrc| s.order.iter().position(|o| o == c).map(|i| ColSrc::Orig(i as u32));
                        d.set_types(types.iter().filter_map(|(c, k)| Some((pos(c)?, Some(k.clone())))));
                        d.set_units(units.iter().filter_map(|(c, u)| Some((pos(c)?, u.clone()))));
                        d.set_invalid(invalid.into_iter().map(|(r, l)| (r, l.iter().filter_map(&pos).collect())));
                        self.chart.rebind(s.doc, &d, &s.order);
                        if self.active == s.doc {
                            self.active = d.id;
                        }
                        self.gpu = None;
                        self.open[i].doc = d;
                        self.open[i].surface = None;
                        self.open[i].calc = None;
                    }
                    Err(e) => self.fail(format!("Gespeichert, aber nicht wieder lesbar: {e}")),
                }
            }
        }
    }

    fn start_find(&mut self, i: usize, from: (u64, usize)) {
        let (v, t, case) = (self.open[i].doc.view.clone(), self.find.text.clone(), self.find.case);
        let id = self.open[i].doc.id;
        self.find.job = Some((id, Job::spawn("Suchen", move |p| v.find(&t, case, from, p))));
    }

    fn find_next(&mut self) {
        if let Some(i) = self.pos(self.active) {
            if !self.find.text.is_empty() {
                let (r, c) = self.open[i].table.cursor;
                let n = self.open[i].doc.view.n_cols();
                self.find.wrapped = false;
                self.start_find(i, if c + 1 < n { (r, c + 1) } else { (r + 1, 0) });
            }
        }
    }

    // ---- Bildexport ------------------------------------------------------------------

    fn export_image(&mut self, img: &egui::ColorImage, ppp: f32) {
        let area = match self.mode {
            Mode::Chart => self.chart.area,
            Mode::Heatmap | Mode::Solid => self.pos(self.active).and_then(|i| self.open[i].surface.as_ref()).map_or(egui::Rect::NOTHING, |s| s.area),
            Mode::Table => egui::Rect::NOTHING,
        };
        let (path, img) = if let Some(s) = self.script.take() {
            self.quit = true;
            (s.out, img.clone())
        } else {
            if !area.is_positive() {
                return;
            }
            let Some(p) = rfd::FileDialog::new().add_filter("PNG-Bild", &["png"]).set_file_name("Diagramm.png").save_file() else {
                return;
            };
            (p, img.region(&area, Some(ppp)))
        };
        let rgb: Vec<u8> = img.pixels().iter().flat_map(|c| [c.r(), c.g(), c.b()]).collect();
        match image::save_buffer(&path, &rgb, img.width() as u32, img.height() as u32, image::ExtendedColorType::Rgb8) {
            Ok(()) => self.say(format!("Bild gespeichert: {}", path.display())),
            Err(e) => self.fail(format!("Bild konnte nicht gespeichert werden: {e}")),
        }
    }

    fn request_image(&self, ctx: &Context) {
        let tx = self.shots.0.clone();
        let c = ctx.clone();
        ctx.request_screenshot(move |shot| {
            let _ = tx.send(shot.clone());
            c.request_repaint();
        });
    }

    // ---- Leisten ---------------------------------------------------------------------

    /// Ansichten als Reiter, rechts Info und Farbschema
    fn views(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for (m, n) in [(Mode::Table, "Tabelle"), (Mode::Chart, "Diagramm"), (Mode::Heatmap, "Heatmap"), (Mode::Solid, "3D-Ansicht")] {
                if kit::tab(ui, n, self.mode == m, VIEWS_H, false).0.clicked() {
                    self.mode = m;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.add_space(8.0);
                let dark = ui.visuals().dark_mode;
                let hint = if dark { "Helle Darstellung" } else { "Dunkle Darstellung" };
                if kit::icon(ui, icons::THEME, false).on_hover_text(hint).clicked() {
                    ui.ctx().set_theme(if dark { egui::Theme::Light } else { egui::Theme::Dark });
                }
                if kit::icon(ui, icons::INFO, false).on_hover_text("Info und Updates").clicked() {
                    self.about = true;
                }
                if let Some(b) = self.updater.badge() {
                    if ui.button(b).clicked() {
                        self.about = true;
                    }
                }
            });
        });
    }

    /// Gelten Rückgängig und Wiederholen gerade den Verschiebungen im Diagramm?
    fn moves(&self, i: usize) -> [bool; 2] {
        let chart = self.mode == Mode::Chart;
        [chart && self.chart.can_undo_move(&self.open[i].doc), chart && self.chart.can_redo_move()]
    }

    fn undo(&mut self, i: usize) {
        if self.moves(i)[0] {
            self.chart.undo_move();
        } else {
            let d = &self.open[i].doc;
            let now = (d.id, d.revision);
            match self.erased.iter().position(|g| g.contains(&now)) {
                Some(g) => self.undo_erase(g),
                None => self.open[i].doc.undo(),
            }
        }
    }

    /// Nimmt eine Löschung in allen Dateien zurück, die seither unverändert sind.
    fn undo_erase(&mut self, g: usize) {
        for o in &mut self.open {
            if self.erased[g].contains(&(o.doc.id, o.doc.revision)) {
                o.doc.undo();
            }
        }
    }

    /// Letzte Löschung, die sich noch zurücknehmen lässt
    fn last_erased(&self) -> Option<usize> {
        self.erased.iter().rposition(|g| self.open.iter().any(|o| g.contains(&(o.doc.id, o.doc.revision))))
    }

    /// Löscht die im Diagramm markierten Messwerte in allen Dateien.
    fn erase(&mut self, what: Erase) {
        if what == Erase::Undo {
            if let Some(g) = self.last_erased() {
                self.undo_erase(g);
            }
            return;
        }
        let marked = self.chart.marked();
        let current = |id: u64, rev: u64| self.open.iter().any(|o| o.doc.id == id && o.doc.stamp == rev && o.doc.ready());
        if marked.iter().any(|m| !current(m.0, m.1)) {
            self.fail("Die Kurven werden gerade neu geladen. Bitte gleich noch einmal.");
            return;
        }
        let total: usize = marked.iter().map(|m| m.3.len()).sum();
        if what == Erase::Values && total > 500_000 {
            self.fail("Für so viele einzelne Werte nimm „Zeilen löschen“.");
            return;
        }
        let (mut group, mut rows_gone) = (vec![], 0);
        for o in &mut self.open {
            let d = &mut o.doc;
            let mine: Vec<_> = marked.iter().filter(|m| m.0 == d.id).collect();
            if mine.is_empty() {
                continue;
            }
            let (start, before) = (d.view.fmt.data_start, d.revision);
            if what == Erase::Values {
                let cols: Vec<_> = mine.iter().filter_map(|m| Some((d.view.col_pos(m.2)?, &m.3))).collect();
                d.set_cells(cols.into_iter().flat_map(|(c, at)| at.iter().map(move |i| (start + *i as u64, c, String::new()))));
            } else {
                let mut rows: Vec<u64> = mine.iter().flat_map(|m| m.3.iter().map(|i| start + *i as u64)).collect();
                rows.sort_unstable();
                rows.dedup();
                rows_gone += rows.len();
                let mut runs: Vec<std::ops::Range<u64>> = vec![];
                for r in rows {
                    match runs.last_mut() {
                        Some(l) if l.end == r => l.end += 1,
                        _ => runs.push(r..r + 1),
                    }
                }
                d.delete_runs(&runs);
            }
            if d.revision != before {
                group.push((d.id, d.revision));
            }
        }
        self.chart.clear_marks();
        if group.is_empty() {
            return;
        }
        let files = if group.len() > 1 { format!(" in {} Dateien", group.len()) } else { String::new() };
        let (n, word) = if what == Erase::Values { (total, "Werte geleert") } else { (rows_gone, "Zeilen gelöscht") };
        let text = format!("{} {word}{files}. Strg+Z nimmt es zurück.", thousands(n as u64));
        self.say(if n == 1 { text.replace("1 Werte", "1 Wert").replace("1 Zeilen", "1 Zeile") } else { text });
        self.erased.push(group);
        if self.erased.len() > 100 {
            self.erased.remove(0);
        }
    }

    fn redo(&mut self, i: usize) {
        if self.moves(i)[1] {
            let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
            self.chart.redo_move(&docs);
        } else {
            let d = &self.open[i].doc;
            let next = d.redo_revision().map(|r| (d.id, r));
            match next.and_then(|n| self.erased.iter().find(|g| g.contains(&n))) {
                Some(g) => {
                    for o in &mut self.open {
                        if o.doc.redo_revision().is_some_and(|r| g.contains(&(o.doc.id, r))) {
                            o.doc.redo();
                        }
                    }
                }
                None => self.open[i].doc.redo(),
            }
        }
    }

    fn ribbon(&mut self, ui: &mut Ui) {
        let cur = self.pos(self.active);
        let (dirty, undo, redo, ready) = cur.map_or((false, false, false, false), |i| {
            let d = &self.open[i].doc;
            let [undo, redo] = self.moves(i);
            (d.dirty(), undo || d.can_undo(), redo || d.can_redo(), d.ready())
        });
        let moves = cur.map_or([false; 2], |i| self.moves(i));
        let idle = self.saving.is_none();
        let on = |ui: &mut Ui, yes: bool, icon: icons::Icon, text: &str, hint: &str| {
            let r = ui.add_enabled_ui(yes, |ui| kit::small(ui, icon, text, false)).inner;
            r.on_hover_text(hint).on_disabled_hover_text(hint).clicked()
        };
        egui::ScrollArea::horizontal().id_salt("menueband").auto_shrink([false, true]).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.set_height(kit::RIBBON);
                kit::group(ui, "Datei", |ui| {
                    if kit::big(ui, icons::OPEN, "Öffnen", false).on_hover_text("Strg+O, oder Dateien ins Fenster ziehen").clicked() {
                        self.open_dialog();
                    }
                    let other = cur.is_some_and(|i| self.open[i].doc.origin.is_some());
                    let save = ui.add_enabled_ui((dirty || other) && idle && ready, |ui| kit::big(ui, icons::SAVE, "Speichern", false)).inner;
                    if save.on_hover_text(if other { "Als CSV speichern (Strg+S)" } else { "Strg+S" }).clicked() {
                        self.save_active();
                    }
                    kit::column(ui, |ui| {
                        let recent = self.settings.recent.clone();
                        let b = kit::small(ui, icons::RECENT, "Mehr ⏷", false).on_hover_text("Zuletzt geöffnete Dateien, Binärdateien und Protokoll");
                        kit::menu(&b, |ui| {
                            let hint = "Herkunft, Prüfsumme und alle Bearbeitungsschritte der offenen Dateien festhalten";
                            if ui.add_enabled(cur.is_some(), egui::Button::new("Protokoll …")).on_hover_text(hint).clicked() {
                                self.report = Some(Report::new());
                            }
                            ui.separator();
                            if ui.button("Binärdatei öffnen …").on_hover_text("Du legst selbst fest, wie die Datei aufgebaut ist.").clicked() {
                                self.pick_binary();
                            }
                            if let Some(i) = cur.filter(|i| matches!(self.open[*i].doc.origin, Some(Origin::Binary(_)))) {
                                if ui.button("Aufbau dieser Datei ändern …").clicked() {
                                    self.open_build(i);
                                }
                            }
                            if !recent.is_empty() {
                                ui.separator();
                                ui.label(RichText::new("Zuletzt geöffnet").weak());
                            }
                            for p in recent {
                                let n = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                                if ui.button(n).on_hover_text(p.display().to_string()).clicked() {
                                    self.open_path(&p);
                                }
                            }
                        });
                        let hint = "Speichern unter, anderes Format oder nur ein Ausschnitt";
                        if on(ui, cur.is_some() && idle && ready, icons::EXPORT, "Export", hint) {
                            self.open_export();
                        }
                        if on(ui, cur.is_some() && self.mode != Mode::Table, icons::IMAGE, "Als Bild", "Diagramm, Heatmap oder 3D-Ansicht als PNG") {
                            self.request_image(ui.ctx());
                        }
                    });
                });
                kit::group(ui, "Bearbeiten", |ui| {
                    let hint = "Kopfzeile, Datenbeginn, Trennzeichen, Dezimaltrenner, Datums- und Zeitformate";
                    let r = ui.add_enabled_ui(ready, |ui| kit::big(ui, icons::IMPORT, "Einlesen", false)).inner;
                    if r.on_hover_text(hint).clicked() {
                        self.open_import(None);
                    }
                    kit::column(ui, |ui| {
                        let hint = if moves[0] { "Letzte Verschiebung im Diagramm zurücknehmen (Strg+Z)" } else { "Strg+Z" };
                        if on(ui, undo, icons::UNDO, "Rückgängig", hint) {
                            self.undo(cur.unwrap());
                        }
                        let hint = if moves[1] { "Zurückgenommene Verschiebung wiederherstellen (Strg+Y)" } else { "Strg+Y" };
                        if on(ui, redo, icons::REDO, "Wiederholen", hint) {
                            self.redo(cur.unwrap());
                        }
                        if on(ui, ready, icons::SEARCH, "Suchen", "Suchen und ersetzen (Strg+F)") {
                            (self.find.open, self.find.focus) = (true, true);
                        }
                    });
                });
                let Some(i) = cur.filter(|_| ready) else { return };
                match self.mode {
                    Mode::Table => self.table_ribbon(ui, i),
                    Mode::Chart => {
                        let Self { chart, split, open, .. } = self;
                        let docs: Vec<&Document> = open.iter().map(|o| &o.doc).collect();
                        if chart.ribbon(ui, split, &docs) {
                            self.trials = Some(Trials::new(&chart.samples(&docs), chart.chosen()));
                        }
                    }
                    Mode::Heatmap | Mode::Solid => {
                        let o = &mut self.open[i];
                        o.surface.get_or_insert_with(|| Surface::new(&o.doc)).ribbon(ui, self.mode == Mode::Solid);
                    }
                }
            });
        });
    }

    fn table_ribbon(&mut self, ui: &mut Ui, i: usize) {
        let o = &self.open[i];
        let (id, col, (rows, cols)) = (o.doc.id, o.table.cursor.1, o.table.selection());
        let some = o.doc.view.n_cols() > 0 && o.doc.view.n_rows() > 0;
        ui.add_enabled_ui(some, |ui| {
            kit::group(ui, "Spalten", |ui| {
                if kit::big(ui, icons::FORMULA, "Berechnete\nSpalte", false)
                    .on_hover_text("Neue Spalte aus einer Formel, z. B. [Kraft] * 2")
                    .clicked()
                {
                    self.formula = Some(FormulaDialog::new(&self.open[i].doc, col, self.chart.targets(id), self.settings.at_end));
                }
                if kit::big(ui, icons::FILTER, "Spalte\nfiltern", false).on_hover_text("Glättet oder filtert die Spalte der aktiven Zelle").clicked()
                {
                    self.filter = Some(FilterDialog::new(id, col, self.chart.targets(id), self.settings.at_end));
                }
                let hint = "Holt Spalten einer anderen Datei in diese, auch bei anderer Abtastrate und ohne gemeinsame Zeit";
                let two = self.open.len() > 1;
                let b = ui.add_enabled_ui(two, |ui| kit::big(ui, icons::LINK, "Dateien\nverknüpfen", false)).inner;
                if b.on_hover_text(hint).on_disabled_hover_text("Öffne dafür mindestens zwei Dateien.").clicked() {
                    self.open_link();
                }
            });
            kit::group(ui, "Auswerten", |ui| {
                let hint = "Sucht in allen Zahlenspalten nach fehlenden Werten, hängenden Sensoren, Übersteuerung und Lücken in der Zeit";
                if kit::big(ui, icons::CHECK, "Daten\nprüfen", false).on_hover_text(hint).clicked() {
                    self.inspect = Some(Inspect::new(id));
                }
                let hint = "Fügt direkt über den Daten eine Zeile ein, die den Kennwert je Spalte berechnet.";
                let b = kit::big(ui, icons::SUM, "Kennwert-\nzeile ⏷", false).on_hover_text(hint);
                let picked = kit::menu(&b, |ui| {
                    let t = if cols.len() == 1 {
                        format!("Für „{}“", self.open[i].doc.view.col_name(col))
                    } else {
                        format!("Für {} markierte Spalten", thousands(cols.len() as u64))
                    };
                    ui.label(RichText::new(t).weak());
                    let list = |ui: &mut Ui| SUMMARIES.into_iter().filter(|(_, n)| ui.button(*n).clicked()).last();
                    let some = list(ui).map(|f| (f, false));
                    ui.separator();
                    let all = ui.menu_button("Für alle Zahlenspalten", |ui| list(ui).map(|f| (f, true)));
                    some.or(all.inner.flatten())
                });
                if let Some(Some(((f, n), all))) = picked {
                    self.add_summary(i, f, n, all);
                }
            });
            kit::group(ui, "Zeichnen", |ui| {
                if kit::big(ui, icons::LINE, "Als\nDiagramm", false).on_hover_text("Zeichnet die markierten Spalten über der X-Achse").clicked() {
                    self.act(i, Action::PlotY(cols.clone()));
                }
                let hint = "Markiere die Messwerte, z. B. alle Punkte eines Scanners. Ohne Markierung wird der Bereich erkannt.";
                if kit::big(ui, icons::HEATMAP, "Als\nHeatmap", false).on_hover_text(hint).clicked() {
                    if cols.len() > 1 {
                        self.act(i, Action::Heatmap(rows, cols));
                    } else {
                        self.mode = Mode::Heatmap;
                    }
                }
            });
        });
    }

    fn add_summary(&mut self, i: usize, f: &str, n: &str, all: bool) {
        let o = &mut self.open[i];
        let (cell, cols) = (o.table.cursor, o.table.selection().1);
        let list: Vec<usize> = if all { (0..o.doc.view.n_cols()).collect() } else { cols.collect() };
        match o.doc.add_summary(f, n, &list) {
            Ok(row) => {
                o.table.go_to((row, cell.1));
                self.say(format!("Zeile „{n}“ über den Daten eingefügt."));
            }
            Err(e) => self.fail(e),
        }
    }

    fn tabs(&mut self, ui: &mut Ui) {
        let mut close = None;
        let hint = "Schließt alle Dateien. Bei ungespeicherten Änderungen wirst du vorher gefragt.";
        let mut all = false;
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(8.0);
            let b = egui::Button::new(RichText::new("✕  Alle schließen").size(12.5)).frame_when_inactive(false);
            all = ui.add(b).on_hover_text(hint).clicked();
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| self.tab_list(ui, &mut close));
        });
        if let Some(id) = close {
            self.request_close(id);
        }
        if all {
            self.request_close_all();
        }
    }

    fn tab_list(&mut self, ui: &mut Ui, close: &mut Option<u64>) {
        egui::ScrollArea::horizontal().id_salt("dateireiter").show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                for o in &self.open {
                    let d = &o.doc;
                    let name = if d.dirty() { format!("{} ●", d.name) } else { d.name.clone() };
                    let (r, shut) = kit::tab(ui, &name, d.id == self.active, TABS_H, true);
                    if r.clicked() {
                        self.active = d.id;
                    }
                    if r.middle_clicked() || shut {
                        *close = Some(d.id);
                    }
                    let hint = if d.dirty() { "\nUngespeicherte Änderungen" } else { "" };
                    r.on_hover_text(format!("{}{hint}", d.path.display()));
                }
            });
        });
    }

    fn find_bar(&mut self, ui: &mut Ui) {
        let Some(i) = self.pos(self.active) else { return };
        ui.horizontal_centered(|ui| {
            ui.label("Suchen");
            let r = ui.add(egui::TextEdit::singleline(&mut self.find.text).desired_width(170.0));
            if std::mem::take(&mut self.find.focus) {
                r.request_focus();
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                self.find_next();
                r.request_focus();
            }
            if ui.button("Weiter").on_hover_text("F3").clicked() {
                self.find_next();
            }
            if self.find.job.is_some() {
                ui.spinner();
            }
            kit::check(ui, &mut self.find.case, "Groß/klein", "Unterscheidet beim Suchen und Ersetzen zwischen großen und kleinen Buchstaben.");
            ui.separator();
            ui.label("Ersetzen durch");
            ui.add(egui::TextEdit::singleline(&mut self.find.replace).desired_width(130.0));
            kit::check(ui, &mut self.find.whole, "nur ganze Zelle", "Ersetzt nur Zellen, deren ganzer Inhalt dem Suchtext entspricht, nicht einzelne Teile darin.");
            let col = self.open[i].table.cursor.1;
            let name = self.open[i].doc.view.col_name(col);
            let short = kit::clip(ui, &name, 140.0, egui::FontId::proportional(13.0), true);
            let hint = format!("Ersetzt nur in der Spalte der aktiven Zelle: „{name}“. Sonst gilt es für alle Spalten.");
            kit::check(ui, &mut self.find.only_col, &format!("nur in „{short}“"), &hint);
            let can = self.open[i].doc.ready() && (!self.find.text.is_empty() || self.find.whole);
            let hint = "Ersetzt in allen Datenzeilen der Datei. Metadaten und Kopfzeile bleiben unverändert.";
            if ui.add_enabled(can, egui::Button::new("Alle ersetzen")).on_hover_text(hint).clicked() {
                let d = &mut self.open[i].doc;
                let src = d.view.col_src(col);
                d.add_rule(Rule {
                    find: self.find.text.clone(),
                    replace: self.find.replace.clone(),
                    whole_cell: self.find.whole,
                    match_case: self.find.case,
                    col: self.find.only_col.then_some(src),
                });
                self.say("Ersetzung ist aktiv und mit Strg+Z umkehrbar. In die Datei kommt sie beim Speichern.");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kit::icon(ui, icons::CLOSE, false).on_hover_text("Suche schließen").clicked() {
                    self.find.open = false;
                }
            });
        });
    }

    /// Bricht die Arbeit ab, die `work` anzeigt. Liefert, ob es etwas abzubrechen gab.
    fn abort(&mut self) -> bool {
        let i = self.pos(self.active);
        if let Some(j) = &self.saving {
            // Die Meldung kommt, sobald das Schreiben wirklich steht.
            j.progress.cancel();
            return true;
        }
        let mut what = None;
        if !self.computing.is_empty() {
            self.computing.clear();
            what = Some("Berechnung abgebrochen.");
        } else if self.find.job.take().is_some() {
            self.find.wrapped = false;
            what = Some("Suche abgebrochen.");
        } else if !self.opening.is_empty() {
            self.opening.clear();
            what = Some("Öffnen abgebrochen.");
        } else if let Some(i) = i.filter(|i| !self.open[*i].doc.ready()) {
            self.close(self.open[i].doc.id);
            what = Some("Einlesen abgebrochen. Die Datei ist wieder geschlossen.");
        }
        if what.is_none() {
            what = match self.mode {
                Mode::Table => None,
                Mode::Chart => self.chart.cancel(),
                Mode::Heatmap | Mode::Solid => i.and_then(|i| self.open[i].surface.as_mut()).and_then(|s| {
                    let gpu = self.gpu.as_mut().filter(|g| g.0 == self.active).map(|g| &mut g.1);
                    s.cancel(self.mode == Mode::Solid, gpu)
                }),
            };
        }
        if let (None, Some(i)) = (what, i) {
            if self.open[i].calc.take().is_some() {
                self.open[i].calc_off = Some(self.open[i].doc.revision);
                what = Some("Formeln abgebrochen. Sie rechnen nach der nächsten Änderung weiter oder über „Formeln rechnen“ unten.");
            }
        }
        if what.is_none() && self.about && self.updater.cancel() {
            what = Some("Update abgebrochen.");
        }
        what.into_iter().for_each(|t| self.say(t));
        what.is_some()
    }

    /// Die wichtigste laufende Arbeit, für die Meldung über der Ansicht
    fn work(&self) -> Option<kit::Busy> {
        let o = self.pos(self.active).map(|i| &self.open[i]);
        if let Some(j) = &self.saving {
            return Some(kit::Busy::of(j, "Datei wird gespeichert"));
        }
        if let Some(c) = self.computing.first() {
            let mut b = kit::Busy::of(&c.job, if c.job.label == "Spalte filtern" { "Spalte wird gefiltert" } else { "Spalte wird berechnet" });
            b.detail = c.name.clone();
            return Some(b);
        }
        if let Some((_, j)) = &self.find.job {
            return Some(kit::Busy::of(j, "Datei wird durchsucht"));
        }
        if let Some(j) = o.and_then(|o| o.doc.index_job.as_ref()) {
            return Some(kit::Busy::of(j, "Zeilen werden erfasst"));
        }
        let own = match self.mode {
            Mode::Table => None,
            Mode::Chart => self.chart.work(),
            Mode::Heatmap | Mode::Solid => o.and_then(|o| o.surface.as_ref()).and_then(|s| s.work(self.mode == Mode::Solid)),
        };
        own.or_else(|| Some(kit::Busy::of(&o?.calc.as_ref()?.1, "Formeln werden berechnet")))
    }

    fn status(&mut self, ui: &mut Ui) {
        let (mut import, mut abort, mut calc, mut build) = (false, false, false, None);
        let work = self.work();
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if let Some(i) = self.pos(self.active) {
                let o = &self.open[i];
                let (v, f) = (&o.doc.view, &o.doc.view.fmt);
                if let Some(s) = &o.doc.origin {
                    let r = kit::cell(ui, files::label(s), matches!(s, Origin::Binary(_))).on_hover_text(files::hint(s, o.doc.size));
                    if r.clicked() && matches!(s, Origin::Binary(_)) {
                        build = Some(i);
                    }
                }
                for t in [
                    if f.enc == Enc::Utf8 { "UTF-8".to_owned() } else { "ANSI".to_owned() },
                    format!("Trennung: {}", delim_name(f.delim)),
                    if f.decimal == b',' { "Dezimalkomma".to_owned() } else { "Dezimalpunkt".to_owned() },
                    f.header_row.map_or("Ohne Kopfzeile".into(), |h| format!("Kopf in Zeile {}, Daten ab {}", h + 1, f.data_start + 1)),
                ] {
                    import |= kit::cell(ui, &t, true).on_hover_text("Einlesen öffnen").clicked();
                }
                kit::cell(ui, &format!("{} Zeilen × {} Spalten", thousands(v.n_rows()), thousands(v.n_cols() as u64)), false);
                kit::cell(ui, &size_text(o.doc.size), false);
                if self.mode == Mode::Table {
                    let (r, c) = o.table.selection();
                    if (r.end - r.start).saturating_mul(c.len() as u64) > 1 {
                        kit::cell(ui, &self.selection_stats(ui, i), false);
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(t) = self.monitor.text(ui.available_width() - if work.is_some() { 260.0 } else { 0.0 }) {
                    let r = kit::cell(ui, &t, true).on_hover_text("Auslastung im Einzelnen zeigen");
                    let size = self.pos(self.active).map(|i| self.open[i].doc.size);
                    let busy = work.as_ref().map(|b| b.title.as_str());
                    kit::panel(&r, "auslastung", |ui| self.monitor.ui(ui, size, busy));
                }
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.add_space(4.0);
                if work.is_some() || !self.opening.is_empty() {
                    abort = ui.small_button("Abbrechen").on_hover_text("Esc").clicked();
                }
                if self.pos(self.active).is_some_and(|i| self.open[i].calc_off == Some(self.open[i].doc.revision)) {
                    calc = ui.small_button("Formeln rechnen").on_hover_text("Die Berechnung wurde abgebrochen.").clicked();
                }
                let bar = |ui: &mut Ui, name: &str, f: f32| {
                    ui.add(egui::ProgressBar::new(f).desired_width(110.0).desired_height(14.0).corner_radius(2).show_percentage());
                    ui.label(RichText::new(name).size(12.0));
                };
                if let Some(j) = &self.saving {
                    bar(ui, "Speichern", j.progress.fraction());
                }
                if let Some(c) = self.computing.first() {
                    bar(ui, "Berechnen", c.job.progress.fraction());
                }
                if let Some(i) = self.pos(self.active) {
                    if let Some((_, j)) = &self.open[i].calc {
                        bar(ui, "Formeln", j.progress.fraction());
                    }
                    if let Some(j) = &self.open[i].doc.index_job {
                        bar(ui, &j.label, j.progress.fraction());
                    }
                    if let Some((n, f)) = self.open[i].surface.as_ref().and_then(Surface::progress) {
                        bar(ui, n, f);
                    }
                }
                if let Some(j) = self.opening.first() {
                    match j.progress.fraction() {
                        f if f > 0.0 => bar(ui, "Öffnen", f),
                        _ => _ = ui.add(egui::Spinner::new().size(14.0)),
                    }
                }
            });
        });
        if let Some(i) = build {
            self.open_build(i);
        }
        if import {
            self.open_import(None);
        }
        if abort {
            self.abort();
        }
        if let (true, Some(i)) = (calc, self.pos(self.active)) {
            self.open[i].calc_off = None;
        }
    }

    fn open_import(&mut self, column: Option<usize>) {
        if let Some(o) = self.pos(self.active).map(|i| &self.open[i]).filter(|o| o.doc.ready()) {
            let known = o.signature.as_ref().is_some_and(|s| self.settings.profiles.contains_key(s));
            self.import = Some(Import::new(&o.doc, column, &self.chart.targets(o.doc.id), known));
        }
    }

    /// Kennwerte der Auswahl; große Auswahlen nur als Anzahl.
    fn selection_stats(&self, ui: &Ui, i: usize) -> String {
        let o = &self.open[i];
        let (r, c) = o.table.selection();
        let n = (r.end - r.start).saturating_mul(c.len() as u64);
        let head = format!("{} Zellen markiert", thousands(n));
        if n > 20_000 {
            return head;
        }
        let key = egui::Id::unique("auswahl");
        let state = (o.doc.id, o.doc.stamp, r.start, r.end, c.start, c.end);
        type Cached = ((u64, u64, u64, u64, usize, usize), String);
        if let Some((s, t)) = ui.data(|d| d.get_temp::<Cached>(key)) {
            if s == state {
                return t;
            }
        }
        let v = &o.doc.view;
        let vals: Vec<f64> = r.flat_map(|r| c.clone().map(move |c| (r, c))).filter_map(|(r, c)| v.cell_number(r, c)).collect();
        let t = if vals.is_empty() {
            head
        } else {
            let m = vals.iter().sum::<f64>() / vals.len() as f64;
            let (a, b) = vals.iter().fold((f64::MAX, f64::MIN), |x, v| (x.0.min(*v), x.1.max(*v)));
            format!("{head} · Mittel {} · Min {} · Max {}", v.format_value(m), v.format_value(a), v.format_value(b))
        };
        ui.data_mut(|d| d.insert_temp(key, (state, t.clone())));
        t
    }

    fn column_panel(&mut self, ui: &mut Ui) {
        let Some(i) = self.pos(self.active) else { return };
        let d = &self.open[i].doc;
        let dark = ui.visuals().dark_mode;
        let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
        if let Some(id) = self.chart.files_ui(ui, &docs, self.active, dark) {
            self.active = id;
        }
        let mut missing = vec![];
        let mut link = false;
        let n = d.view.n_cols();
        // Breite Dateien: Namen nur für sichtbare Einträge bilden.
        let name = |c: usize| {
            let u = d.view.col_unit(c);
            if u.is_empty() { d.view.col_name(c) } else { format!("{} [{u}]", d.view.col_name(c)) }
        };
        kit::section(ui, "x", "X-Achse", true, |ui| {
            if d.ready() {
                let mut x = self.chart.x_of(&docs, d);
                if super::axis_picker(ui, "Spalte", &d.view, &mut x, "Zeilennummer") {
                    missing = self.chart.set_x(&docs, d.id, x);
                }
                let hint = "X aus einer anderen Datei, zum Beispiel der Weg einer Prüfmaschine zu den Werten eines Sensors";
                link = docs.len() > 1 && kit::buttons(ui, &[("Aus anderer Datei …", hint, true)]).is_some();
            }
        });
        let mut toggle = None;
        kit::section(ui, "y", format!("Y-Werte ({} Spalten)", thousands(n as u64)), true, |ui| {
            kit::wide(ui, egui::TextEdit::singleline(&mut self.col_filter).hint_text("Spalte suchen …").id(egui::Id::unique("spalte_suchen")));
            let f = self.col_filter.trim();
            let list: Vec<usize> =
                if f.is_empty() { (0..n).collect() } else { (0..n).filter(|&c| super::matches(&name(c), f)).take(5000).collect() };
            ui.spacing_mut().item_spacing.y = 1.0;
            egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, kit::ROW - 2.0, list.len(), |ui, r| {
                for &c in &list[r] {
                    let mut on = self.chart.has(d.id, d.view.col_src(c));
                    if kit::check_row(ui, &mut on, &name(c), "Zeichnet diese Spalte als Kurve, auch für die anderen angehakten Dateien.").changed() {
                        toggle = Some(c);
                    }
                }
            });
        });
        if let Some(c) = toggle {
            missing = self.chart.toggle(&docs, d.id, c);
        }
        if !missing.is_empty() {
            self.say(format!("Diese Spalte fehlt in: {}", missing.join(", ")));
        }
        if link {
            self.open_link();
        }
    }

    fn table_ui(&mut self, ui: &mut Ui) {
        let Some(i) = self.pos(self.active) else { return };
        bar("formelzeile", ui, 30.0, kit::of(ui).surface).show(ui, |ui| self.formula_bar(ui, i));
        let o = &mut self.open[i];
        for a in table::show(ui, &mut o.doc, &mut o.table) {
            self.act(i, a);
        }
    }

    fn act(&mut self, i: usize, a: Action) {
        let d = &self.open[i].doc;
        let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
        match a {
            Action::PlotY(r) => {
                let many = r.len() > 20;
                for c in r.take(20) {
                    if !self.chart.has(d.id, d.view.col_src(c)) {
                        self.chart.toggle(&docs, d.id, c);
                    }
                }
                self.mode = Mode::Chart;
                if many {
                    self.say("Es wurden die ersten 20 Spalten übernommen. Für viele Spalten eignet sich die Heatmap.");
                }
            }
            Action::PlotX(s) => {
                self.chart.set_x(&docs, d.id, Axis::Col(s));
                self.say("X-Achse gesetzt.");
            }
            Action::Formula(c) => self.formula = Some(FormulaDialog::new(d, c, self.chart.targets(d.id), self.settings.at_end)),
            Action::Heatmap(rows, cols) => {
                let o = &mut self.open[i];
                let s = o.surface.get_or_insert_with(|| Surface::new(&o.doc));
                match s.set_range(&o.doc, &super::surface::range_text(&rows, &cols)) {
                    Ok(()) => self.mode = Mode::Heatmap,
                    Err(e) => self.fail(e),
                }
            }
            Action::Filter(col) => self.filter = Some(FilterDialog::new(d.id, col, self.chart.targets(d.id), self.settings.at_end)),
            Action::Import(c) => self.open_import(c),
            Action::Units(cols) => {
                self.open_import(None);
                if let Some(m) = &mut self.import {
                    m.add_unit(cols);
                }
            }
            Action::Reparsed => self.chart.reparsed(d),
            Action::Error(m) => self.fail(m),
            Action::Message(m) => self.say(m),
        }
    }

    /// Zellname, Funktionen und Formel oder Inhalt der aktiven Zelle, angeordnet wie in Excel.
    fn formula_bar(&mut self, ui: &mut Ui, i: usize) {
        let o = &mut self.open[i];
        let cell = (o.table.cursor.0, o.table.cursor.1);
        let d = &mut o.doc;
        if d.view.n_cols() == 0 || d.view.n_rows() == 0 {
            return;
        }
        let in_col = cell.0 >= d.view.fmt.data_start && !d.view.is_edited(cell.0, cell.1);
        let mut error = None;
        ui.horizontal_centered(|ui| {
            let (name, _) = ui.allocate_exact_size(egui::vec2(96.0, kit::ROW - 2.0), egui::Sense::hover());
            let v = ui.visuals();
            let edge = v.widgets.inactive.bg_stroke;
            ui.painter().rect(name, 2.0, v.extreme_bg_color, edge, egui::StrokeKind::Inside);
            let at = format!("{}{}", calc::letters(cell.1), cell.0 + 1);
            ui.painter().text(name.center(), egui::Align2::CENTER_CENTER, at, kit::bold(13.0), v.text_color());
            let own = d.cell_formula(cell.0, cell.1).map(|f| (f.0, f.1.map(str::to_owned)));
            let of_col = if own.is_none() && in_col { d.column_formula(cell.1).map(|f| (f.0, f.1.map(str::to_owned))) } else { None };
            let at = (d.id, cell.0, cell.1);
            let is_col = of_col.is_some();
            let cur = own.or(of_col);
            let shown = cur.as_ref().map_or_else(|| d.view.cell(cell.0, cell.1), |f| f.0.clone());
            if !self.bar.editing || self.bar.at != at {
                self.bar = FormulaBar { at, text: shown.clone(), editing: false };
            }
            let hint = "Funktionen. Eine Formel beginnt mit =, z. B. =MITTELWERT(B22:B100) oder =MAX([Spaltenname]).";
            let fx = kit::icon(ui, icons::FX, false).on_hover_text(hint);
            if let Some(Some(t)) = kit::menu(&fx, function_menu) {
                if !self.bar.text.starts_with('=') {
                    self.bar.text = "=".into();
                }
                self.bar.text += &t;
                self.bar.editing = true;
            }
            if is_col {
                ui.label(RichText::new("Spaltenformel").weak()).on_hover_text("Gilt für alle Zeilen dieser Spalte");
            }
            if let Some(e) = cur.and_then(|f| f.1) {
                ui.colored_label(ui.visuals().error_fg_color, "⚠").on_hover_text(e);
            }
            let w = ui.available_width();
            let r = super::complete::formula_edit(ui, egui::Id::unique("formelfeld"), &mut self.bar.text, w, d, false);
            self.bar.editing |= r.has_focus();
            let enter = ui.input(|i| i.key_pressed(Key::Enter));
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                self.bar.editing = false;
            } else if r.lost_focus() {
                let text = self.bar.text.clone();
                let done = if text == shown {
                    Ok(())
                } else if is_col && text.starts_with('=') {
                    d.set_column_formula(cell.1, &text)
                } else {
                    table::commit(d, cell, text)
                };
                // Eine fehlerhafte Formel bleibt nach Enter zum Verbessern stehen.
                self.bar.editing = done.is_err() && enter;
                error = done.err();
            }
        });
        if let Some(e) = error {
            self.fail(e);
        }
    }

    // ---- Dialoge ---------------------------------------------------------------------

    fn open_export(&mut self) {
        let Some(i) = self.pos(self.active) else { return };
        let o = &self.open[i];
        let v = &o.doc.view;
        let (r, c) = o.table.selection();
        let start = v.fmt.data_start;
        let sel = (r.start.saturating_sub(start) + 1, r.end.saturating_sub(start).max(1));
        let multi = r.end - r.start > 1;
        self.export = Some(ExportDialog {
            doc: o.doc.id,
            opts: SaveOpts::like(v),
            all_rows: true,
            rows: if multi { sel } else { (1, v.n_data_rows().max(1)) },
            all_cols: true,
            cols: if c.len() > 1 { (c.start + 1, c.end) } else { (1, v.n_cols()) },
        });
    }

    fn dialogs(&mut self, ctx: &Context) {
        self.source_dialogs(ctx);
        self.export_dialog(ctx);
        self.formula_dialog(ctx);
        self.filter_dialog(ctx);
        self.link_dialog(ctx);
        self.study_dialogs(ctx);
        self.import_dialog(ctx);
        self.about_dialog(ctx);
        self.confirm_dialog(ctx);
    }

    /// Rückfragen zum Inhalt einer Datei, eine nach der anderen
    fn source_dialogs(&mut self, ctx: &Context) {
        if let Some(c) = self.choices.first_mut() {
            if let Some(go) = c.show(ctx) {
                let c = self.choices.remove(0);
                for o in if go { c.origins() } else { vec![] } {
                    self.open_origin(c.path.clone(), o);
                }
            }
            return;
        }
        let Some(b) = self.builds.first_mut() else { return };
        let Some(go) = b.show(ctx, &mut self.settings.templates) else { return };
        let b = self.builds.remove(0);
        if !go {
            return;
        }
        if b.remember {
            self.settings.layouts.insert(files::extension(&b.path), b.layout.clone());
        }
        // Der alte Stand macht Platz, solange darin keine eigene Arbeit steckt.
        let same = b.replaces.and_then(|id| self.pos(id)).is_some_and(|i| self.open[i].doc.origin == Some(Origin::Binary(b.layout.clone())));
        if let Some(id) = b.replaces.filter(|id| !same && self.pos(*id).is_some_and(|i| !self.open[i].doc.dirty())) {
            self.close(id);
        }
        self.open_origin(b.path, Origin::Binary(b.layout));
    }

    fn export_dialog(&mut self, ctx: &Context) {
        let Some(mut e) = self.export.take() else { return };
        let Some(i) = self.pos(e.doc) else { return };
        let (nr, nc) = (self.open[i].doc.view.n_data_rows().max(1), self.open[i].doc.view.n_cols());
        let (mut keep, mut foot) = (true, None);
        kit::window(ctx, "Exportieren", 440.0).open(&mut keep).show(ctx, |ui| {
            let (w, o) = (120.0, &mut e.opts);
            kit::prop_w(ui, w, "Trennzeichen", "", |ui| delim_combo(ui, "ed", &mut o.delim));
            kit::prop_w(ui, w, "Dezimaltrenner", "", |ui| decimal_combo(ui, "ez", &mut o.decimal));
            kit::prop_w(ui, w, "Kodierung", "", |ui| enc_combo(ui, "ek", &mut o.enc));
            kit::prop_w(ui, w, "", "", |ui| {
                let hint = "Schreibt eine unsichtbare Kennung an den Dateianfang, damit Excel Umlaute und Sonderzeichen richtig anzeigt. Nur bei UTF-8 nötig.";
                ui.add_enabled_ui(o.enc == Enc::Utf8, |ui| kit::check(ui, &mut o.bom, "Für Excel kennzeichnen (BOM)", hint));
            });
            let hint = "Übernimmt die Angaben über der Tabelle, zum Beispiel Datum, Prüfer und Parameter. Ausgeschaltet beginnt die Datei mit der Kopfzeile.";
            kit::prop_w(ui, w, "Metadaten", "", |ui| kit::check(ui, &mut o.meta, "Zeilen vor der Tabelle mitschreiben", hint));
            for (n, all, (a, b), max) in [("Datenzeilen", &mut e.all_rows, (&mut e.rows.0, &mut e.rows.1), nr)] {
                kit::prop_w(ui, w, n, "", |ui| {
                    kit::check(ui, all, "alle", "Exportiert alle Datenzeilen. Ausschalten, um einen Bereich von Zeilen anzugeben.");
                    ui.add_enabled_ui(!*all, |ui| {
                        let low = *a;
                        kit::span(ui, |ui, k| if k == 0 { ui.add(super::num(a).range(1..=max)) } else { ui.add(super::num(b).range(low..=max)) })
                    });
                });
            }
            kit::prop_w(ui, w, "Spalten", "", |ui| {
                kit::check(ui, &mut e.all_cols, "alle", "Exportiert alle Spalten. Ausschalten, um einen Bereich von Spalten anzugeben.");
                ui.add_enabled_ui(!e.all_cols, |ui| {
                    let (a, b) = (&mut e.cols.0, &mut e.cols.1);
                    let low = *a;
                    kit::span(ui, |ui, k| if k == 0 { ui.add(super::num(a).range(1..=nc)) } else { ui.add(super::num(b).range(low..=nc)) })
                });
            });
            kit::prop_w(ui, w, "Ausdünnen", "1 schreibt jede Zeile, 10 nur jede zehnte.", |ui| {
                kit::wide(ui, super::num(&mut e.opts.step).range(1..=1_000_000).prefix("jede ").suffix(". Zeile"))
            });
            if e.opts.delim == b',' && e.opts.decimal == b',' {
                kit::note(ui, "Komma ist Trennzeichen und Dezimaltrenner zugleich. Zahlen werden deshalb in Anführungszeichen gesetzt.");
            }
            foot = kit::footer(ui, "Speichern unter …", true);
        });
        if foot == Some(false) {
            return;
        }
        let go = foot.is_some();
        if go {
            let d = &self.open[i].doc;
            let mut dlg = rfd::FileDialog::new().add_filter("CSV", &["csv", "tsv", "txt"]);
            dlg = dlg.set_file_name(if d.origin.is_some() { files::csv_name(&d.name) } else { d.name.clone() });
            if let Some(dir) = d.path.parent() {
                dlg = dlg.set_directory(dir);
            }
            if let Some(p) = dlg.save_file() {
                let mut o = e.opts.clone();
                o.rows = (!e.all_rows).then(|| e.rows.0 - 1..e.rows.1);
                o.cols = (!e.all_cols).then(|| e.cols.0 - 1..e.cols.1);
                self.start_save(i, p, o, false);
                return;
            }
        }
        if keep {
            self.export = Some(e);
        }
    }

    fn formula_dialog(&mut self, ctx: &Context) {
        let Some(mut f) = self.formula.take() else { return };
        let Some(i) = self.pos(f.doc) else { return };
        let v = &self.open[i].doc.view;
        let mut keep = true;
        let (mut go, mut foot) = (false, None);
        let files = self.file_items(f.doc);
        kit::window(ctx, "Berechnete Spalte", 700.0).open(&mut keep).show(ctx, |ui| {
            let w = ui.available_width();
            let r = super::complete::formula_edit(ui, FormulaDialog::field(), &mut f.text, w, &self.open[i].doc, true);
            go = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            kit::row(ui, |ui| {
                if ui.button("Spalte einfügen").on_hover_text("Öffnet die Liste der Spalten. Weitertippen filtert sie.").clicked() {
                    f.text.push('[');
                    super::complete::focus_end(ui.ctx(), FormulaDialog::field(), &f.text);
                }
                ui.menu_button("Funktion einfügen ⏷", |ui| {
                    if let Some(t) = function_menu(ui) {
                        f.text += &t;
                    }
                });
            });
            kit::note(ui, "Tippe einen Teil des Spaltennamens, wähle mit ↑ ↓ und übernimm mit Enter. Beispiel: ([Kraft] - B3) * 9,81");
            ui.add_space(4.0);
            let name = v.col_name(f.col);
            f.place.ui(ui, &name, &format!("„{name}“ durch das Ergebnis ersetzen (einmalig)"));
            kit::note(ui, "Eine neue Spalte rechnet bei Änderungen mit.");
            ui.add_enabled_ui(f.place != Place::Replace, |ui| {
                kit::prop_w(ui, 60.0, "Name", "", |ui| kit::wide(ui, egui::TextEdit::singleline(&mut f.name)));
            });
            ui.add_space(4.0);
            super::pick_files(ui, "Anlegen in", &files, f.doc, &mut f.files);
            if let Some(e) = &f.error {
                kit::error(ui, e);
            }
            foot = kit::footer(ui, "Berechnen", true);
        });
        if foot == Some(false) {
            return;
        }
        go |= foot.is_some();
        if go {
            match self.add_formula(&f) {
                Ok(n) => {
                    if n > 1 {
                        self.say(format!("Spalte in {n} Dateien angelegt."));
                    }
                    return;
                }
                Err(e) => f.error = Some(e),
            }
        }
        if keep {
            self.formula = Some(f);
        }
    }

    /// Offene Dateien für die Auswahl in Fenstern.
    fn file_items(&self, doc: u64) -> Vec<super::FileItem> {
        let same = self.chart.peers(doc);
        let ready = self.open.iter().filter(|o| o.doc.ready());
        ready.map(|o| super::FileItem { id: o.doc.id, name: o.doc.name.clone(), same: same.contains(&o.doc.id) }).collect()
    }

    /// Gewählte Dateien mit der Stelle der Spalte, die in `doc` an Position `col` steht.
    fn places(&self, doc: u64, col: usize, files: &HashSet<u64>) -> Vec<(usize, Option<usize>)> {
        let key = self.pos(doc).and_then(|i| Names::new(&self.open[i].doc.view).keys.get(col).cloned()).unwrap_or_default();
        let chosen = (0..self.open.len()).filter(|&k| files.contains(&self.open[k].doc.id) && self.open[k].doc.ready());
        chosen.map(|k| (k, if self.open[k].doc.id == doc { Some(col) } else { Names::new(&self.open[k].doc.view).find(&key) })).collect()
    }

    /// Legt die Formelspalte in allen gewählten Dateien an, oder in keiner, wenn sie irgendwo nicht passt.
    fn add_formula(&mut self, f: &FormulaDialog) -> Result<usize, String> {
        let places = self.places(f.doc, f.col, &f.files);
        for (k, at) in &places {
            let d = &self.open[*k].doc;
            let mut r = calc::bind(&d.view, &Names::new(&d.view), &f.text).map(|_| ());
            if f.place == Place::Replace && at.is_none() {
                r = Err("Die zu ersetzende Spalte fehlt.".into());
            }
            r.map_err(|e| if places.len() > 1 { format!("{}: {e}", d.name) } else { e })?;
        }
        for (k, at) in &places {
            let d = &mut self.open[*k].doc;
            if f.place != Place::Replace {
                let at = f.place.index(*at, d.view.n_cols());
                d.add_formula_col(at, &f.name, "", &f.text)?;
                self.settings.at_end = f.place == Place::End;
                // Am Ende wäre die neue Spalte sonst oft nicht zu sehen.
                let t = &mut self.open[*k].table;
                t.go_to((t.cursor.0, at));
                continue;
            }
            let (view, text, at) = (d.view.clone(), f.text.clone(), at.unwrap());
            self.computing.push(Computing {
                doc: d.id,
                rev: d.revision,
                at,
                replace: true,
                name: d.view.col_name(at),
                unit: d.view.col_unit(at),
                note: format!("berechnet mit {text}"),
                job: Job::spawn("Spalte berechnen", move |p| calc::column_values(&view, &text, p)),
            });
        }
        self.share(f.doc, f.col, &f.files, Redo::Formula { text: f.text.clone(), name: f.name.clone(), place: f.place });
        Ok(places.len())
    }

    fn filter_dialog(&mut self, ctx: &Context) {
        let Some(mut f) = self.filter.take() else { return };
        let Some(i) = self.pos(f.doc) else { return };
        if f.col >= self.open[i].doc.view.n_cols() {
            return;
        }
        let name = self.open[i].doc.view.col_name(f.col);
        let (mut keep, mut foot) = (true, None);
        let files = self.file_items(f.doc);
        kit::window(ctx, "Spalte filtern", 500.0).open(&mut keep).show(ctx, |ui| {
            ui.add(egui::Label::new(RichText::new(&name).font(kit::bold(13.0))).truncate());
            super::chart::steps_ui(ui, &mut f.steps, f.rate, None, |_| {});
            if f.steps.iter().any(Step::needs_rate) {
                let mut auto = f.rate.is_none();
                let hint = "Berechnet die Abtastrate aus den Abständen der X-Werte. Ausschalten, um sie selbst einzutragen.";
                if kit::check_row(ui, &mut auto, "Abtastrate aus der X-Achse des Diagramms", hint).changed() {
                    f.rate = (!auto).then_some(1000.0);
                }
                if let Some(r) = &mut f.rate {
                    kit::prop(ui, "Abtastrate", "", |ui| kit::wide(ui, super::num(r).range(1e-9..=1e12).suffix(" Hz")));
                }
            }
            ui.separator();
            f.place.ui(ui, &name, "Spalte ersetzen");
            super::pick_files(ui, "Anwenden in", &files, f.doc, &mut f.files);
            if let Some(e) = &f.error {
                kit::error(ui, e);
            }
            kit::note(ui, "Mit sofortiger Vorschau geht das im Diagramm unter „Vorverarbeitung“.");
            foot = kit::footer(ui, "Anwenden", !f.steps.is_empty() && self.computing.is_empty());
        });
        if foot == Some(false) {
            return;
        }
        if foot.is_some() {
            self.run_filter(&f);
        } else if keep {
            self.filter = Some(f);
        }
    }

    /// Merkt sich eine Spalte, die in allen Dateien mit gleichem Kopf entstanden ist.
    fn share(&mut self, doc: u64, col: usize, files: &HashSet<u64>, what: Redo) {
        let Some(i) = self.pos(doc) else { return };
        let Some(key) = Names::new(&self.open[i].doc.view).keys.get(col).cloned() else { return };
        // Nur offene Dateien zählen, auch wenn das Diagramm von einer gerade geschlossenen noch nichts weiß.
        if self.chart.peers(doc).iter().all(|p| files.contains(p) || self.pos(*p).is_none()) {
            self.shared.push(Shared { key, files: files.clone(), what });
        }
    }

    /// Berechnet gefilterte Spalten in den gewählten Dateien.
    fn run_filter(&mut self, f: &FilterDialog) {
        let Some(i) = self.pos(f.doc) else { return };
        let name = self.open[i].doc.view.col_name(f.col);
        {
            let places = self.places(f.doc, f.col, &f.files);
            let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
            let mut missing = vec![];
            for (k, at) in places {
                let d = docs[k];
                let Some(at) = at else {
                    missing.push(d.name.clone());
                    continue;
                };
                let x = self.chart.x_of(&docs, d);
                let (view, steps, rate) = (d.view.clone(), f.steps.clone(), f.rate);
                let axes = [x, Axis::Col(d.view.col_src(at))];
                self.computing.push(Computing {
                    doc: d.id,
                    rev: d.revision,
                    at: f.place.index(Some(at), d.view.n_cols()),
                    replace: f.place == Place::Replace,
                    unit: d.view.col_unit(at),
                    name: if f.place == Place::Replace { name.clone() } else { format!("{name} (gefiltert)") },
                    note: format!("aus „{name}“: {}", f.steps.iter().map(Step::describe).collect::<Vec<_>>().join(", ")),
                    job: Job::spawn("Spalte filtern", move |p| {
                        let mut v = view.axis_values(&axes, p)?;
                        let (mut y, x) = (v.pop()?, v.pop()?);
                        let rate = rate.or_else(|| dsp::sample_rate(&x)).unwrap_or(f64::NAN);
                        Some(dsp::apply_in(&x, &mut y, &steps, rate, p).map(|()| y))
                    }),
                });
            }
            if f.place != Place::Replace {
                self.settings.at_end = f.place == Place::End;
            }
            if !missing.is_empty() {
                self.fail(format!("„{name}“ fehlt in: {}", missing.join(", ")));
            }
        }
        self.share(f.doc, f.col, &f.files, Redo::Filter { steps: f.steps.clone(), rate: f.rate, place: f.place });
    }

    fn open_link(&mut self) {
        let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
        self.link = Link::new(&docs, self.active);
        if self.link.is_none() {
            self.fail("Öffne zuerst beide Dateien, die du verknüpfen willst.");
        }
    }

    fn link_dialog(&mut self, ctx: &Context) {
        let Some(mut l) = self.link.take() else { return };
        let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
        let Some(done) = l.show(ctx, &docs) else {
            self.link = Some(l);
            return;
        };
        let (Done::Columns(list, show, note), Some(i)) = (done, self.pos(l.target)) else { return };
        let made = self.open[i].doc.put_columns(&list);
        self.open[i].doc.note_last(list.len(), &note);
        self.active = l.target;
        let v = &self.open[i].doc.view;
        if let Some((x, y)) = show.and_then(|(k, y)| Some((*made.get(k)?, v.col_pos(y)?))) {
            let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
            self.chart.show_linked(&docs, l.target, l.source, Axis::Col(x), y);
            self.mode = Mode::Chart;
        }
        let names: Vec<String> = list.iter().map(|c| format!("„{}“", c.0)).collect();
        self.say(format!("{} in „{}“ übernommen.", names.join(", "), self.open[i].doc.name));
    }

    fn study_dialogs(&mut self, ctx: &Context) {
        let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
        let mut acts = vec![];
        if let Some(mut w) = self.inspect.take() {
            let act = w.show(ctx, &docs);
            // Nach „Zeigen“ soll die Tabelle frei liegen.
            self.inspect = act.is_none().then_some(w);
            acts.extend(act);
        }
        if let Some(mut w) = self.trials.take() {
            let act = w.show(ctx, &self.chart.samples(&docs), &docs);
            self.trials = act.is_none().then_some(w);
            acts.extend(act);
        }
        let mut save = None;
        if let Some(mut w) = self.report.take() {
            match w.show(ctx, &docs, &self.chart.describe(&docs)) {
                Some(report::Done::Save(t)) => save = Some(t),
                Some(report::Done::Close) => {}
                None => self.report = Some(w),
            }
        }
        for a in acts {
            self.study(a);
        }
        if let Some(t) = save {
            let near = self.pos(self.active).map(|i| self.open[i].doc.path.clone()).unwrap_or_default();
            let name = format!("{} Protokoll.md", near.file_stem().unwrap_or_default().to_string_lossy());
            let dlg = rfd::FileDialog::new().add_filter("Markdown", &["md"]).add_filter("Text", &["txt"]);
            if let Some(p) = dlg.set_directory(near.parent().unwrap_or(Path::new(""))).set_file_name(name).save_file() {
                match std::fs::write(&p, t) {
                    Ok(()) => self.say(format!("Protokoll gespeichert: {}", p.display())),
                    Err(e) => self.fail(format!("Das Protokoll ließ sich nicht speichern: {e}")),
                }
            }
        }
    }

    fn study(&mut self, a: Act) {
        match a {
            Act::Close => {}
            Act::Open(name, text) => {
                let near = self.pos(self.active).map(|i| self.open[i].doc.path.clone()).unwrap_or_default();
                // Aus einem Namen mit Zeichen wie „/“ würde sonst ein Ordner.
                let name: String = name.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
                let d = Document::from_text(&near, &name, text);
                self.active = d.id;
                self.open.push(Open::new(d));
                self.mode = Mode::Table;
                self.say(format!("„{name}“ ist eine neue Tabelle und noch nicht gespeichert."));
            }
            Act::Column(doc, row, col) => {
                if let Some(i) = self.pos(doc) {
                    self.open[i].table.go_to((row, col));
                    (self.active, self.mode) = (doc, Mode::Table);
                }
            }
            Act::Formula(doc, name, unit, text) => {
                let Some(i) = self.pos(doc) else { return };
                let d = &mut self.open[i].doc;
                let n = d.view.n_cols();
                let title = d.titled(&name, &unit);
                match d.add_formula_col(n, &title, &unit, &text) {
                    Ok(()) => {
                        let top = self.open[i].doc.view.fmt.data_start;
                        self.open[i].table.go_to((top, n));
                        (self.active, self.mode) = (doc, Mode::Table);
                        self.say(format!("Spalte „{name}“ mit der Umrechnungsformel angefügt."));
                    }
                    Err(e) => self.fail(e),
                }
            }
        }
    }

    fn import_dialog(&mut self, ctx: &Context) {
        let Some(mut m) = self.import.take() else { return };
        let Some(i) = self.pos(m.doc).filter(|&i| self.open[i].doc.ready()) else { return };
        let mut keep = true;
        let mut done = None;
        let files = self.file_items(m.doc);
        kit::window(ctx, "Einlesen", 1000.0).min_width(880.0).open(&mut keep).show(ctx, |ui| done = m.ui(ui, &self.open[i].doc, &files));
        let Some(read) = done else {
            if keep && !m.cancel {
                self.import = Some(m);
            }
            return;
        };
        self.remember_read(&read);
        let o = &self.open[i];
        if let Some(sig) = o.signature.clone() {
            if m.remember {
                self.settings.profiles.insert(sig, read.profile(&o.doc.detected));
            } else {
                self.settings.profiles.remove(&sig);
            }
        }
        let lost = |o: &Open| read.targets.contains(&o.doc.id) && o.doc.dirty() && read.reparses(&o.doc.view.fmt);
        if self.open.iter().any(lost) {
            self.confirm = Some(Confirm::Reparse(read));
        } else {
            self.apply_read(&read);
        }
    }

    /// Neue Dateien gleichen Aufbaus werden in dieser Sitzung genauso gelesen.
    fn remember_read(&mut self, read: &ReadAs) {
        for t in &read.targets {
            if let Some(o) = self.open.iter().find(|o| o.doc.id == *t) {
                if let Some(sig) = &o.signature {
                    self.reads.retain(|r| r.0 != *t);
                    self.reads.push((*t, sig.clone(), read.profile(&o.doc.detected)));
                }
            }
        }
    }

    fn apply_read(&mut self, read: &ReadAs) {
        for o in self.open.iter_mut().filter(|o| read.targets.contains(&o.doc.id)) {
            let f = read.format_for(&o.doc.view.fmt);
            o.units = Some(read.units.clone());
            o.invalid = Some(read.invalid.clone());
            // Wer nur Einheiten oder ungültige Werte ändert, behält Ansicht und Einstellungen.
            let names = Names::new(&o.doc.view);
            let types = read.types.iter().filter_map(|(n, t)| Some((o.doc.view.col_src(names.find(n)?), t.clone()))).collect::<HashMap<_, _>>();
            if f == o.doc.view.fmt && types == *o.doc.view.types {
                continue;
            }
            o.doc.set_format(f);
            o.types = Some(read.types.clone());
            o.surface = None;
            o.table = TableState::default();
            // Fehlen Zeilen im Index noch, folgt der Rest nach dem Einlesen.
            self.chart.reparsed(&o.doc);
        }
    }

    fn about_dialog(&mut self, ctx: &Context) {
        let mut open = self.about;
        let mut restart = false;
        kit::window(ctx, "Info", 400.0).open(&mut open).show(ctx, |ui| {
            ui.label(RichText::new("tiny_csv").font(kit::bold(20.0)));
            kit::prop(ui, "Version", "", |ui| ui.label(env!("CARGO_PKG_VERSION")));
            kit::prop(ui, "Zweck", "", |ui| ui.label("Werkzeug für Messdaten im CSV-Format"));
            kit::prop(ui, "Lizenz", "", |ui| ui.label("MIT"));
            kit::prop(ui, "Projektseite", "", |ui| ui.hyperlink_to("GitHub", env!("CARGO_PKG_REPOSITORY")));
            ui.separator();
            restart = self.updater.ui(ui);
            let hint = "Fragt bei jedem Start auf GitHub nach einer neueren Version. Messdaten werden dabei nicht übertragen.";
            kit::check(ui, &mut self.settings.auto_update, "Beim Start nach Updates suchen (Anfrage an GitHub)", hint);
        });
        self.about = open;
        if restart {
            if self.open.iter().any(|o| o.doc.dirty()) {
                self.confirm = Some(Confirm::Restart);
            } else {
                self.updater.apply();
            }
        }
    }

    fn confirm_dialog(&mut self, ctx: &Context) {
        let Some(c) = &self.confirm else { return };
        let dirty: Vec<&str> = self.open.iter().filter(|o| o.doc.dirty()).map(|o| o.doc.name.as_str()).collect();
        let (text, yes) = match c {
            Confirm::CloseDoc(id) => {
                let n = self.pos(*id).map_or("", |i| self.open[i].doc.name.as_str());
                (format!("{n} hat ungespeicherte Änderungen."), "Ohne Speichern schließen")
            }
            Confirm::CloseAll => {
                let more = if dirty.len() > 8 { format!(" und {} weiteren", dirty.len() - 8) } else { String::new() };
                let list = dirty[..dirty.len().min(8)].join(", ");
                (format!("{} von {} Dateien haben ungespeicherte Änderungen: {list}{more}.", dirty.len(), self.open.len()), "Ohne Speichern schließen")
            }
            Confirm::Quit => (format!("Ungespeicherte Änderungen in: {}", dirty.join(", ")), "Ohne Speichern beenden"),
            Confirm::Restart => (format!("Ungespeicherte Änderungen in: {}", dirty.join(", ")), "Verwerfen und aktualisieren"),
            Confirm::Reparse(..) => {
                ("Mit anderem Trennzeichen wird die Datei neu eingelesen. Deine Änderungen gehen dabei verloren.".into(), "Neu einlesen")
            }
        };
        let closing: Option<Vec<u64>> = match c {
            Confirm::CloseDoc(id) => Some(vec![*id]),
            Confirm::CloseAll => Some(self.open.iter().map(|o| o.doc.id).collect()),
            _ => None,
        };
        let mut answer = None;
        let mut save = false;
        egui::Modal::new(egui::Id::unique("frage")).show(ctx, |ui| {
            ui.set_width(if closing.is_some() { 500.0 } else { 400.0 });
            ui.label(text);
            ui.add_space(8.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if closing.is_some() {
                    save = kit::primary(ui, "Speichern und schließen", self.saving.is_none());
                    if ui.add(egui::Button::new(yes).min_size(egui::vec2(96.0, 26.0))).clicked() {
                        answer = Some(true);
                    }
                } else if kit::primary(ui, yes, true) {
                    answer = Some(true);
                }
                let no = egui::Button::new("Abbrechen").min_size(egui::vec2(96.0, 26.0));
                if ui.add(no).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    answer = Some(false);
                }
            });
        });
        if let (true, Some(list)) = (save, closing) {
            self.confirm = None;
            self.closing = list;
        } else if let Some(a) = answer {
            let c = self.confirm.take().unwrap();
            if a {
                match c {
                    Confirm::CloseDoc(id) => self.close(id),
                    Confirm::CloseAll => self.close_all(),
                    Confirm::Quit => self.quit = true,
                    Confirm::Restart => self.updater.apply(),
                    Confirm::Reparse(read) => self.apply_read(&read),
                }
            }
        }
    }

    fn shortcuts(&mut self, ctx: &Context) {
        let hit = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(m, k)));
        if hit(Modifiers::COMMAND, Key::O) {
            self.open_dialog();
        }
        if hit(Modifiers::COMMAND, Key::S) {
            self.save_active();
        }
        if hit(Modifiers::COMMAND, Key::F) {
            self.find.open = true;
            self.find.focus = true;
        }
        if hit(Modifiers::NONE, Key::F3) {
            self.find_next();
        }
        if hit(Modifiers::COMMAND, Key::W) && self.active != 0 {
            self.request_close(self.active);
        }
        if !ctx.text_edit_focused() {
            if let Some(i) = self.pos(self.active) {
                if hit(Modifiers::COMMAND, Key::Z) {
                    self.undo(i);
                }
                if hit(Modifiers::COMMAND, Key::Y) || hit(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) {
                    self.redo(i);
                }
            }
        }
        // Eingaben, Menüs und Rückfragen haben selbst Verwendung für Escape.
        let taken = self.confirm.is_some()
            || self.bar.editing
            || egui::Popup::is_any_open(ctx)
            || self.pos(self.active).is_some_and(|i| self.open[i].table.editing());
        if !taken && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.abort();
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect());
        for p in dropped {
            self.open_path(&p);
        }
    }

    fn welcome(&mut self, ui: &mut Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.25);
            ui.label(RichText::new("Messdaten hierher ziehen").font(kit::bold(20.0)));
            ui.add_space(6.0);
            ui.label(RichText::new("CSV und Text, auch gepackt, Excel, Parquet, MATLAB, HDF5 und Binärdateien").weak());
            ui.add_space(6.0);
            if kit::primary(ui, "Datei öffnen", true) {
                self.open_dialog();
            }
            let recent = self.settings.recent.clone();
            if !recent.is_empty() {
                ui.add_space(18.0);
                ui.label(RichText::new("Zuletzt geöffnet").weak());
                for p in recent.iter().take(8) {
                    let n = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    if ui.link(n).on_hover_text(p.display().to_string()).clicked() {
                        self.open_path(p);
                    }
                }
            }
        });
    }

    /// Führt die Schritte für ein automatisches Bildschirmfoto aus.
    fn run_script(&mut self, ctx: &Context) {
        let Some(s) = &mut self.script else { return };
        // Die Rückfragen selbst aufnehmen
        if s.mode == "auswahl" && !self.choices.is_empty() || s.mode == "aufbau" && !self.builds.is_empty() {
            s.frames += 1;
            let at = s.frames;
            if let (1, Some(b)) = (at, self.builds.first_mut()) {
                b.demo();
            }
            if at == 60 {
                self.request_image(ctx);
            }
            ctx.request_repaint();
            return;
        }
        let ready = !self.open.is_empty() && self.opening.is_empty() && self.open.iter().all(|o| o.doc.ready());
        if !ready {
            ctx.request_repaint();
            return;
        }
        s.frames += 1;
        let (frames, mode) = (s.frames, s.mode.clone());
        ctx.request_repaint();
        if frames == 1 {
            self.mode = match mode.as_str() {
                "tabelle" => Mode::Table,
                "heatmap" | "heatmap-zeit" | "heatmap-messen" | "ausreisser" | "glatt" => Mode::Heatmap,
                "3d" | "3d-zeit" | "3d-messen" | "3d-alle" | "3d-ungueltig" => Mode::Solid,
                _ => Mode::Chart,
            };
            match mode.as_str() {
                "export" => self.open_export(),
                "schliessen" => {
                    self.open.iter_mut().for_each(|o| o.doc.set_cells([(1, 0, "1".to_owned())]));
                    self.request_close_all();
                }
                "info" => self.about = true,
                "dunkel" => ctx.set_theme(egui::Theme::Dark),
                "format" => self.open_import(None),
                "formel-alle" => {
                    self.mode = Mode::Table;
                    let mut f = FormulaDialog::new(&self.open[0].doc, 1, self.open.iter().map(|o| o.doc.id).collect(), false);
                    f.text = format!("{} * 2", f.text);
                    let r = self.add_formula(&f);
                    self.say(format!("{r:?}"));
                }
                "rechnen" => {
                    self.mode = Mode::Table;
                    self.active = self.open[0].doc.id;
                    let o = &mut self.open[0];
                    let cols: Vec<usize> = (0..o.doc.view.n_cols()).collect();
                    let _ = o.doc.add_formula_col(2, "Kraft doppelt", "", "GLATT([Kraft]; 21) * 2");
                    let row = o.doc.add_summary("MITTELWERT", "Mittelwert", &cols).unwrap_or(0);
                    let _ = o.doc.add_summary("MAX", "Maximum", &cols);
                    o.table.go_to((row, 1));
                }
                "einheit" => {
                    self.open_import(None);
                    if let Some(m) = &mut self.import {
                        m.add_unit(4..24);
                        m.add_invalid(Invalid { codes: vec![-999.0], max: Some(2.0), ..Default::default() });
                    }
                }
                "ausfuellen" => {
                    self.mode = Mode::Table;
                    let o = &mut self.open[0];
                    o.doc.put_column(5, false, "Test", "", None);
                    let _ = o.doc.set_formula(1, 5, "=E2*2");
                    let n = o.doc.view.n_rows();
                    let r = o.doc.fill_down(1..n, 5..6);
                    o.table.go_to((1, 5));
                    self.say(format!("{r:?}"));
                }
                _ => {}
            }
            if self.mode == Mode::Chart {
                let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
                for d in &docs {
                    self.chart.join(&docs, self.active, d.id);
                }
                let v = &self.open[0].doc.view;
                let first = (1..v.n_cols()).find(|c| v.kind(*c) == crate::core::detect::Kind::Number).unwrap_or(0);
                self.chart.toggle(&docs, self.active, first);
                if matches!(mode.as_str(), "getrennt" | "spalten") {
                    self.chart.toggle(&docs, self.active, first + 1);
                }
                if mode.starts_with("bestfit") || mode == "einrasten" {
                    self.chart.toggle(&docs, self.active, first + 1);
                }
                self.chart.demo(&mode);
                if mode == "messen-eine" {
                    // Alle gezeichnet, aber nur die gewählte Datei angehakt
                    docs.iter().filter(|d| d.id != self.active).for_each(|d| self.chart.leave(d.id));
                }
                self.chart.form = match mode.as_str() {
                    "punkte" | "einrasten" => super::chart::Form::Scatter,
                    "balken" => super::chart::Form::Bar,
                    "histogramm" => super::chart::Form::Histogram,
                    "spektrum" => super::chart::Form::Spectrum,
                    _ => super::chart::Form::Line,
                };
            }
        }
        if frames == 30 && matches!(mode.as_str(), "einrasten" | "auslastung") {
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique(mode.as_str()), true));
        }
        if frames == 30 && mode == "beschaeftigt" {
            let job = Job::spawn("Suchen", |p| {
                p.total.store(100, std::sync::atomic::Ordering::Relaxed);
                p.add(37);
                std::thread::sleep(Duration::from_secs(60));
                None
            });
            self.find.job = Some((self.active, job));
        }
        if frames == 60 && mode == "bestfit-fertig" {
            self.chart.close_fit(true);
        }
        if frames == 2 && mode.starts_with("verknuepf") {
            self.open_link();
        }
        if frames == 2 && mode == "pruefen" {
            self.inspect = Some(Inspect::new(self.open[0].doc.id));
        }
        if frames == 2 && mode == "protokoll" {
            self.report = Some(Report::new());
        }
        if frames == 2 && (mode == "mittel" || mode == "kennlinie") {
            let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
            docs.iter().for_each(|d| drop(self.chart.set_x(&docs, d.id, Axis::Col(ColSrc::Orig(0)))));
        }
        if frames == 40 && (mode == "mittel" || mode == "kennlinie") {
            let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
            let mut t = Trials::new(&self.chart.samples(&docs), self.chart.chosen());
            if mode == "kennlinie" {
                t.tab = Tab::Line;
            }
            self.trials = Some(t);
        }
        if mode == "dazu" && frames == 30 {
            // Alle bis auf die letzte Datei auswerten, die letzte danach öffnen
            let ids: Vec<u64> = self.open.iter().map(|o| o.doc.id).collect();
            let mut f = FormulaDialog::new(&self.open[0].doc, 1, ids.clone(), false);
            (f.text, f.name, f.place) = ("[Kraft] * 2".into(), "Kraft doppelt".into(), Place::End);
            let last = self.open.last().map(|o| (o.doc.id, o.doc.path.clone()));
            if let Some((id, p)) = last {
                self.close(id);
                f.files.remove(&id);
                if let Some(s) = &mut self.script {
                    s.later = Some(p);
                }
            }
            let _ = self.add_formula(&f);
            self.chart.series.iter_mut().for_each(|s| s.steps = vec![Step::MovingAvg(51)]);
        }
        if mode == "dazu" && frames == 60 {
            if let Some(p) = self.script.as_mut().and_then(|s| s.later.take()) {
                self.open_path(&p);
            }
        }
        if mode == "verknuepft" && frames > 20 {
            if let Some(l) = &mut self.link {
                l.confirm = !l.busy();
            }
        }
        if frames == 2 && mode == "zeitformat" {
            self.open_import(Some(0));
        }
        if frames == 2 && mode == "formel" {
            self.formula = Some(FormulaDialog::new(&self.open[0].doc, 1, self.open.iter().map(|o| o.doc.id).collect(), true));
        }
        if let (20, "formel", Some(f)) = (frames, mode.as_str(), &mut self.formula) {
            f.text = "2 * [kraft".into();
            super::complete::focus_end(ctx, FormulaDialog::field(), &f.text);
        }
        self.open.iter_mut().filter_map(|o| o.surface.as_mut()).for_each(|s| s.demo(&mode, frames));
        if mode == "suchen" && frames == 30 {
            self.col_filter = "Kr".into();
            super::complete::focus_end(ctx, egui::Id::unique("spalte_suchen"), &self.col_filter);
        }
        if mode == "loeschen" && frames == 40 {
            self.chart.mark_rows(&(1000..1400).chain([2500, 5200]).collect::<Vec<_>>());
        }
        // Erst nach dem ersten Bild, damit auch der Wechsel zu sehen ist
        if mode.ends_with("ungueltig") && frames == 60 {
            let d = &self.open[0].doc;
            let mut m = Import::new(d, None, &[d.id], false);
            m.suggest(&d.view);
            let read = m.read_as(d);
            self.apply_read(&read);
            if mode == "tabelle-ungueltig" {
                self.mode = Mode::Table;
            }
        }
        if mode.ends_with("-zeit") && frames == 30 {
            for o in &mut self.open {
                if let (Some(s), Some(t)) = (&mut o.surface, o.doc.view.date_clock()) {
                    (s.spec.x, s.spec.y) = (t, Axis::Row);
                }
            }
        }
        let busy = self.chart.busy()
            || self.link.as_ref().is_some_and(Link::busy)
            || self.inspect.as_ref().is_some_and(Inspect::busy)
            || self.trials.as_ref().is_some_and(Trials::busy)
            || self.report.as_ref().is_some_and(Report::busy)
            || self.open.iter().any(|o| o.surface.as_ref().is_some_and(|s| s.progress().is_some()));
        if frames >= 90 && (!busy || mode == "beschaeftigt") && frames % 60 == 30 {
            self.request_image(ctx);
        }
    }
}

impl FormulaDialog {
    fn field() -> egui::Id {
        egui::Id::unique("spaltenformel")
    }

    fn new(d: &Document, col: usize, files: Vec<u64>, at_end: bool) -> Self {
        let names = Names::new(&d.view);
        let name = names.keys.get(col).cloned().unwrap_or_default();
        Self {
            doc: d.id,
            col,
            text: format!("[{name}]"),
            name: format!("{name} neu"),
            place: Place::fresh(at_end),
            files: files.into_iter().collect(),
            error: None,
        }
    }
}

impl FilterDialog {
    fn new(doc: u64, col: usize, files: Vec<u64>, at_end: bool) -> Self {
        Self { doc, col, steps: vec![], rate: None, place: Place::fresh(at_end), files: files.into_iter().collect(), error: None }
    }
}

/// Funktionsübersicht; liefert den Text der angeklickten Funktion.
fn function_menu(ui: &mut Ui) -> Option<String> {
    let mut pick = None;
    for (group, list) in calc::HELP {
        ui.menu_button(*group, |ui| {
            for (f, hint) in *list {
                if ui.button(RichText::new(*f).monospace()).on_hover_text(*hint).clicked() {
                    pick = Some((*f).to_owned());
                }
            }
        });
    }
    pick
}

/// Leiste fester Höhe über die ganze Breite
fn bar(id: &'static str, ui: &Ui, height: f32, fill: Color32) -> egui::Panel {
    let _ = ui;
    let side = if matches!(id, "ansichten" | "dateien") { 0 } else { 8 };
    let frame = egui::Frame::new().fill(fill).inner_margin(egui::Margin::symmetric(side, 0));
    egui::Panel::top(id).exact_size(height).resizable(false).frame(frame)
}

/// Leiste unter einer Ansicht: was von den Daten gerade zu sehen ist
fn strip(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let frame = egui::Frame::new().fill(kit::of(ui).surface).inner_margin(egui::Margin::symmetric(10, 2));
    egui::Panel::bottom("vollstaendigkeit").exact_size(28.0).resizable(false).frame(frame).show(ui, add);
}

impl eframe::App for App {
    /// Automatische Bildschirmfotos sollen nicht von Fokus und Maus des Rechners abhängen.
    fn raw_input_hook(&mut self, _ctx: &Context, raw: &mut egui::RawInput) {
        if self.script.is_some() {
            raw.focused = true;
            raw.events.clear();
        }
    }

    fn ui(&mut self, root: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        self.poll(&ctx);
        self.shortcuts(&ctx);
        self.run_script(&ctx);
        let data = self.pos(self.active).map(|i| self.open[i].doc.view.data.clone());
        self.monitor.watch(data.as_ref(), frame.info().cpu_usage);
        if ctx.input(|i| i.focused) {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit && self.open.iter().any(|o| o.doc.dirty()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm = Some(Confirm::Quit);
        }
        if self.quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        {
            let Self { chart, open, .. } = self;
            // Document liegt in Open; das Diagramm braucht nur die Dokumente.
            chart.update(&open.iter().map(|o| &o.doc).collect::<Vec<_>>());
        }

        let c = kit::of(root);
        bar("ansichten", root, VIEWS_H, c.chrome).show(root, |ui| self.views(ui));
        bar("werkzeuge", root, kit::RIBBON + 8.0, c.surface).show(root, |ui| {
            ui.add_space(5.0);
            self.ribbon(ui);
        });
        if !self.open.is_empty() {
            bar("dateien", root, TABS_H, c.chrome).show(root, |ui| self.tabs(ui));
        }
        if self.find.open && !self.open.is_empty() {
            bar("suche", root, 34.0, c.surface).show(root, |ui| self.find_bar(ui));
        }
        egui::Panel::bottom("status").exact_size(24.0).frame(egui::Frame::new().fill(c.chrome)).show(root, |ui| self.status(ui));
        let dark = root.visuals().dark_mode;
        let side = kit::side_frame(root);
        if !self.open.is_empty() && self.mode == Mode::Chart {
            egui::Panel::left("leiste_links").default_size(250.0).min_size(190.0).frame(side).show(root, |ui| self.column_panel(ui));
            let req = egui::Panel::right("leiste_kurven").default_size(290.0).min_size(250.0).frame(side).show(root, |ui| {
                let Self { chart, open, .. } = self;
                chart.side_panel(ui, &open.iter().map(|o| &o.doc).collect::<Vec<_>>(), dark)
            });
            if let Some(Request::AddColumn { doc, name, unit, vals, note }) = req.inner {
                if let Some(i) = self.pos(doc) {
                    let d = &mut self.open[i].doc;
                    let n = d.view.n_cols();
                    d.put_column(n, false, &name, &unit, Some(&vals));
                    d.note_last(1, &note);
                    self.say(format!("Spalte „{name}“ am Tabellenende angefügt. Speichern nicht vergessen."));
                }
            }
        }
        if let (Some(i), true) = (self.pos(self.active), matches!(self.mode, Mode::Heatmap | Mode::Solid)) {
            let o = &mut self.open[i];
            let three_d = self.mode == Mode::Solid;
            if o.doc.ready() {
                let s = o.surface.get_or_insert_with(|| Surface::new(&o.doc));
                egui::Panel::right("leiste_raster")
                    .default_size(290.0)
                    .min_size(250.0)
                    .frame(side)
                    .show(root, |ui| s.side_panel(ui, &o.doc, three_d, o.table.selection()));
            }
        }
        let central = egui::CentralPanel::default().frame(egui::Frame::new().fill(root.visuals().extreme_bg_color));
        central.show(root, |ui| {
            let area = ui.max_rect();
            let Some(i) = self.pos(self.active) else {
                if self.opening.is_empty() {
                    self.welcome(ui);
                } else {
                    ui.centered_and_justified(|ui| ui.add(egui::Spinner::new().size(28.0)));
                }
                return;
            };
            match self.mode {
                Mode::Table => self.table_ui(ui),
                Mode::Chart => {
                    self.chart.restorable = self.last_erased().is_some();
                    strip(ui, |ui| self.chart.strip(ui));
                    if self.chart.needs_notice() {
                        let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
                        self.chart.notice(ui, &docs);
                    }
                    if self.split {
                        let f = egui::Frame::new();
                        let p = egui::Panel::bottom("tabelle_unten").resizable(true).default_size(220.0).min_size(100.0).frame(f);
                        p.show(ui, |ui| {
                            // Die Tabelle meldet ihre Fläche nicht; ohne das schnappte der Trennbalken beim Loslassen zurück.
                            ui.expand_to_include_rect(ui.max_rect());
                            self.table_ui(ui);
                        });
                    }
                    let Self { chart, open, .. } = self;
                    egui::Frame::new().inner_margin(AROUND).show(ui, |ui| chart.show(ui, &open.iter().map(|o| &o.doc).collect::<Vec<_>>(), dark));
                    if let Some(w) = self.chart.wish.take() {
                        self.erase(w);
                    }
                }
                Mode::Heatmap | Mode::Solid => {
                    let o = &mut self.open[i];
                    let Some(s) = &mut o.surface else {
                        ui.centered_and_justified(|ui| ui.add(egui::Spinner::new().size(28.0)));
                        return;
                    };
                    strip(ui, |ui| s.strip(ui, self.mode == Mode::Solid));
                    if self.mode == Mode::Heatmap {
                        egui::Frame::new().inner_margin(8).show(ui, |ui| s.heatmap(ui, &o.doc, self.budget));
                    } else if let Some(rs) = frame.wgpu_render_state() {
                        s.solid(ui, &o.doc, rs, &mut self.gpu, self.budget);
                    }
                }
            }
            if let Some(b) = self.work() {
                kit::busy(ui, area, &b);
            }
        });
        self.dialogs(&ctx);
        if self.mode == Mode::Chart {
            let Self { chart, open, .. } = self;
            chart.windows(&ctx, &open.iter().map(|o| &o.doc).collect::<Vec<_>>());
        }
        if matches!(self.mode, Mode::Heatmap | Mode::Solid) {
            if let Some(o) = self.pos(self.active).map(|i| &mut self.open[i]) {
                if let Some(s) = &mut o.surface {
                    s.windows(&ctx, &o.doc);
                }
            }
        }

        if let Some((text, error, since)) = &self.toast {
            let age = since.elapsed();
            let life = Duration::from_secs(if *error { 12 } else { 5 });
            if age > life {
                self.toast = None;
            } else {
                let mut close = false;
                egui::Area::new(egui::Id::unique("hinweis")).anchor(egui::Align2::CENTER_BOTTOM, [0.0, -44.0]).order(egui::Order::Foreground).show(
                    &ctx,
                    |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if *error {
                                    ui.colored_label(ui.visuals().error_fg_color, "⚠");
                                }
                                ui.label(text);
                                close = ui.small_button("✕").clicked();
                            });
                        });
                    },
                );
                ctx.request_repaint_after(life - age);
                if close {
                    self.toast = None;
                }
            }
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.script.is_none() {
            self.settings.snap = self.chart.snap.clone();
            self.settings.measure = self.chart.measure.clone();
            self.settings.spectrum = self.chart.spec.clone();
            eframe::set_value(storage, "einstellungen", &self.settings);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Die ganze Anwendung ohne Fenster
    struct Run {
        app: App,
        ctx: Context,
        frame: eframe::Frame,
        time: f64,
        texts: Vec<(String, egui::Rect)>,
        shapes: Vec<String>,
    }

    impl Run {
        fn new(files: &[PathBuf]) -> Self {
            let mut app = App::with(Settings::default(), None);
            files.iter().for_each(|f| app.open_path(f));
            let ctx = Context::default();
            kit::style(&ctx);
            let mut r = Self { app, ctx, frame: eframe::Frame::_new_kittest(), time: 0.0, texts: vec![], shapes: vec![] };
            let n = files.len();
            r.until(|a| a.open.len() == n && a.open.iter().all(|o| o.doc.ready() && !o.fresh));
            // Geöffnet wird parallel; die Reihenfolge der Reiter hinge sonst vom Zufall ab.
            r.app.open.sort_by_key(|o| files.iter().position(|f| std::path::absolute(f).ok().as_ref() == Some(&o.doc.path)));
            r
        }

        fn draw(&mut self, events: Vec<egui::Event>) {
            self.time += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
                time: Some(self.time),
                focused: true,
                events,
                ..Default::default()
            };
            let Self { app, ctx, frame, .. } = self;
            let mut out = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, frame));
            out.textures_delta.clear();
            let above = |s: &&egui::epaint::ClippedShape| s.shape.visual_bounding_rect().max.y < 770.0;
            self.shapes = out.shapes.iter().filter(above).map(|s| format!("{:?}", s.shape)).collect();
            self.texts = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.visual_bounding_rect().intersect(s.clip_rect))),
                    _ => None,
                })
                .collect();
        }

        fn until(&mut self, done: impl Fn(&App) -> bool) {
            for _ in 0..600 {
                self.draw(vec![]);
                if done(&self.app) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("wird nicht fertig");
        }

        /// Klickt auf eine sichtbare Beschriftung.
        fn press(&mut self, text: &str) {
            for _ in 0..3 {
                self.draw(vec![]);
            }
            self.press_seen(text);
        }

        fn press_seen(&mut self, text: &str) {
            let hit = self.texts.iter().rev().find(|t| t.0 == text && t.1.is_positive());
            let pos = hit.unwrap_or_else(|| panic!("„{text}“ ist nicht zu sehen")).1.center();
            self.draw(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let button = egui::PointerButton::Primary;
                self.draw(vec![egui::Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }]);
            }
            self.draw(vec![]);
        }

        /// Alles Gezeichnete über der Statusleiste, ohne Maus darüber
        fn picture(&mut self) -> Vec<String> {
            self.draw(vec![egui::Event::PointerMoved(egui::pos2(640.0, 790.0))]);
            self.until(|a| !a.chart.busy() && !a.open.iter().any(|o| o.surface.as_ref().is_some_and(|s| s.progress().is_some())));
            // Einblendungen sind nach einer Sekunde fertig.
            (0..20).for_each(|_| self.draw(vec![]));
            self.shapes.clone()
        }

        /// Drückt auf eine Beschriftung und verlangt, dass danach etwas anders aussieht.
        fn works(&mut self, text: &str) {
            let before = self.picture();
            self.press_seen(text);
            assert!(self.picture() != before, "„{text}“ ändert nichts");
        }

        /// Öffnet ein Menü des Menübands und wählt einen Eintrag.
        fn pick(&mut self, menu: &str, item: &str) {
            let before = self.picture();
            self.press_seen(menu);
            self.press(item);
            self.press_key(egui::Key::Escape);
            assert!(self.picture() != before, "„{menu}“ → „{item}“ ändert nichts");
        }

        fn press_key(&mut self, key: egui::Key) {
            let modifiers = Modifiers::NONE;
            self.draw(vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
            self.draw(vec![]);
        }

        fn cell(&self, i: usize, r: u64, c: usize) -> String {
            self.app.open[i].doc.view.cell(r, c)
        }
    }

    fn two_files() -> (tempfile::TempDir, Vec<PathBuf>) {
        let t = tempfile::tempdir().unwrap();
        let files = [10, 20].map(|k| {
            let p = t.path().join(format!("v{k}.csv"));
            let text = (0..50).fold(String::from("Zeit;Kraft\n"), |s, i| s + &format!("{i};{}\n", i * k));
            std::fs::write(&p, text).unwrap();
            p
        });
        (t, files.to_vec())
    }

    /// Ein Sensor mit 100 Hz und Zeit, eine Prüfmaschine mit 40 Hz ohne Zeit, 5 s später gestartet
    fn sensor_and_machine() -> (tempfile::TempDir, Vec<PathBuf>) {
        let t = tempfile::tempdir().unwrap();
        let load = |t: f64| ((t - 10.0) / 30.0).clamp(0.0, 1.0).powf(1.5) - ((t - 50.0) / 12.0).clamp(0.0, 1.0);
        let sensor = (0..8000).fold(String::from("Zeit;Dehnung\ns;\n"), |s, i| {
            let t = f64::from(i) / 100.0;
            s + &format!("{t:.2};{:.5}\n", 7.0 - 3.0 * load(t)).replace('.', ",")
        });
        let machine = (0..2600).fold(String::from("Last (N);Weg (mm)\n"), |s, i| {
            let t = f64::from(i) / 40.0 + 5.0;
            s + &format!("{:.4};{:.4}\n", 400.0 * load(t), t * 0.1).replace('.', ",")
        });
        let files = [("sensor.csv", sensor), ("maschine.csv", machine)].map(|(n, text)| {
            let p = t.path().join(n);
            std::fs::write(&p, text).unwrap();
            p
        });
        (t, files.to_vec())
    }

    #[test]
    fn dateien_verknuepfen() {
        let (_t, files) = sensor_and_machine();
        let mut r = Run::new(&files);
        let at = |r: &Run, n: &str| r.app.open.iter().position(|o| o.doc.name == n).unwrap();
        let (s, m) = (at(&r, "sensor.csv"), at(&r, "maschine.csv"));
        let (sensor, machine) = (r.app.open[s].doc.id, r.app.open[m].doc.id);
        // Auch von der Maschine aus ist die Datei mit Zeit das Ziel.
        r.app.active = machine;
        r.app.mode = Mode::Table;
        r.press("Dateien\nverknüpfen");
        assert_eq!(r.app.link.as_ref().map(|l| (l.target, l.source)), Some((sensor, machine)));
        r.until(|a| a.link.as_ref().is_some_and(|l| l.hit.is_some() && !l.busy()));
        let l = r.app.link.as_ref().unwrap();
        assert!((1.0 / l.map.step - 40.0).abs() < 0.02 && (l.map.start - 5.0).abs() < 0.03, "{:?}", l.map);
        assert!(l.hit.unwrap().r < -0.999);
        let found = l.map;
        // Jede Art der Zuordnung, dann zurück
        r.press("Gleiche Dauer");
        r.press("Ähnliches Signal");
        r.until(|a| a.link.as_ref().is_some_and(|l| !l.busy()));
        assert_eq!(r.app.link.as_ref().unwrap().map, found);
        r.press("Extrapolieren");
        r.press("Übernehmen");
        r.until(|a| a.link.is_none());
        r.until(|a| !a.chart.busy());
        let d = &r.app.open[s].doc;
        assert_eq!((d.view.n_cols(), d.view.col_name(2), d.view.col_unit(2)), (4, "Last".into(), "N".into()));
        assert_eq!((d.view.col_name(3), d.view.col_unit(3)), ("Weg".into(), "mm".into()));
        // Der Weg folgt der Zeit des Sensors, über die Maschine hinaus verlängert.
        for row in [2, 1002, 4002, 7902] {
            let v = d.view.cell_number(row, 3).unwrap();
            assert!((v - (row - 2) as f64 / 1000.0).abs() < 0.02, "{row}: {v}");
        }
        let docs: Vec<&Document> = r.app.open.iter().map(|o| &o.doc).collect();
        assert!(r.app.mode == Mode::Chart && r.app.chart.x_of(&docs, d) == Axis::Col(d.view.col_src(3)) && r.app.chart.has(sensor, d.view.col_src(1)));
        assert!(!(0..2).any(|c| r.app.chart.has(machine, ColSrc::Orig(c))));
        // Noch einmal ersetzt die Spalten, und ein Schritt nimmt beide zurück.
        r.press("Aus anderer Datei …");
        r.until(|a| a.link.as_ref().is_some_and(|l| l.hit.is_some() && !l.busy()));
        r.press("Gleiche Dauer");
        r.press("Übernehmen");
        r.until(|a| a.link.is_none());
        let d = &mut r.app.open[s].doc;
        assert_eq!(d.view.n_cols(), 4);
        d.undo();
        d.undo();
        assert_eq!(d.view.n_cols(), 2);
        r.until(|a| !a.chart.busy());
    }

    /// Zwei Belastungen eines Sensors: Kraft auf und ab, Signal mit Hysterese
    fn loads() -> (tempfile::TempDir, Run) {
        let t = tempfile::tempdir().unwrap();
        let files = [0.0, 0.5].map(|off| {
            let p = t.path().join(format!("lauf{off}.csv"));
            let text = (0..=1000).fold(String::from("Kraft [N];Signal [mV]\n"), |s, i| {
                let x = f64::from(if i <= 500 { i } else { 1000 - i }) / 5.0;
                let back = if i > 500 { 4.0 * (1.0 - ((x - 50.0) / 50.0).powi(2)) } else { 0.0 };
                s + &format!("{x};{}\n", 10.0 + 2.0 * x + back + off).replace('.', ",")
            });
            std::fs::write(&p, text).unwrap();
            p
        });
        let mut r = Run::new(&files);
        let App { chart, open, .. } = &mut r.app;
        let docs: Vec<&Document> = open.iter().map(|o| &o.doc).collect();
        for d in &docs {
            chart.set_x(&docs, d.id, Axis::Col(ColSrc::Orig(0)));
            if !chart.has(d.id, ColSrc::Orig(1)) {
                chart.toggle(&docs, d.id, 1);
            }
        }
        r.app.mode = Mode::Chart;
        r.until(|a| !a.chart.busy());
        (t, r)
    }

    #[test]
    fn kennlinie_und_mittelkurve() {
        let (_t, mut r) = loads();
        r.press("Mittel, Kennlinie");
        r.until(|a| a.trials.as_ref().is_some_and(|t| !t.busy()));
        r.press("Kennlinie");
        r.until(|a| a.trials.as_ref().is_some_and(|t| t.line().is_some()));
        let c = r.app.trials.as_ref().unwrap().line().unwrap().clone();
        assert!(c.mean.curves == 2 && (c.slope - 2.0).abs() < 0.02 && (c.hysteresis.unwrap() - 2.0).abs() < 0.1, "{c:?}");
        // Die Umrechnung kommt als Formel in die Tabelle und trifft die Kraft.
        r.press("Umgerechnete Spalte anlegen");
        assert!(r.app.mode == Mode::Table && r.app.trials.is_none());
        let i = r.app.pos(r.app.active).unwrap();
        r.until(|a| !a.open[i].doc.calc_pending() && a.open[i].calc.is_none());
        let v = &r.app.open[i].doc.view;
        assert_eq!((v.n_cols(), v.col_name(2)), (3, "Kraft aus Signal [N]".into()), "{}", v.col_name(2));
        for row in [1, 251, 501, 900] {
            let (x, y) = (v.cell_number(row, 0).unwrap(), v.cell_number(row, 2).unwrap());
            assert!((x - y).abs() < 2.5, "{row}: {x} {y}");
        }
        // Die Mittelkurve wird eine eigene, ungespeicherte Tabelle.
        r.app.mode = Mode::Chart;
        r.until(|a| !a.chart.busy());
        r.press("Mittel, Kennlinie");
        r.until(|a| a.trials.as_ref().is_some_and(|t| !t.busy()));
        r.press("Mittelkurve als Tabelle öffnen");
        r.until(|a| a.open.iter().all(|o| o.doc.ready()));
        let d = &r.app.open[2].doc;
        assert!(r.app.open.len() == 3 && d.dirty() && d.made());
        assert_eq!((d.view.n_data_rows(), d.view.n_cols(), d.view.col_name(5)), (500, 9, "Signal Rückweg [mV]".into()));
        assert!((d.view.cell_number(250, 1).unwrap() - 110.0).abs() < 0.8, "{}", d.view.cell(250, 1));
    }

    #[test]
    fn daten_pruefen_und_protokoll() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("sensor.csv");
        let text = (0..2000).filter(|i| !(700..720).contains(i)).fold(String::from("Zeit [s];Gut;Haengt\n"), |s, i| {
            let y = (f64::from(i) * 0.01).sin();
            let h = if (1000..1300).contains(&i) { 0.5 } else { y };
            s + &format!("{};{y};{h}\n", f64::from(i) / 100.0).replace('.', ",")
        });
        std::fs::write(&p, text).unwrap();
        let mut r = Run::new(&[p]);
        r.app.mode = Mode::Table;
        r.press("Daten\nprüfen");
        r.until(|a| a.inspect.as_ref().is_some_and(|w| w.result().is_some()));
        assert_eq!(r.app.inspect.as_ref().unwrap().result(), Some((3, 1, 1)));
        r.press("Zeigen");
        assert!(r.app.inspect.is_none() && r.app.open[0].table.cursor == (700, 0), "{:?}", r.app.open[0].table.cursor);
        r.press("Daten\nprüfen");
        r.until(|a| a.inspect.as_ref().is_some_and(|w| w.result().is_some()));
        r.press("Befund als Tabelle öffnen");
        r.until(|a| a.open.len() == 2 && a.open[1].doc.ready());
        assert_eq!((r.app.open[1].doc.view.n_data_rows(), r.cell(1, 3, 0)), (3, "Haengt".into()));
        // Das Protokoll nennt Prüfsumme und jeden Schritt.
        r.app.open[0].doc.add_formula_col(3, "Doppelt", "", "[Gut] * 2").unwrap();
        r.app.report = Some(Report::new());
        r.draw(vec![]);
        r.until(|a| a.report.as_ref().is_some_and(|w| !w.busy()));
        let docs: Vec<&Document> = r.app.open.iter().map(|o| &o.doc).collect();
        let text = r.app.report.as_ref().unwrap().text(&docs, &r.app.chart.describe(&docs));
        let sum = text.lines().find_map(|l| l.strip_prefix("- SHA-256: ")).unwrap();
        assert!(sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()), "{sum}");
        assert!(text.contains("Spalte D „Doppelt“: Formel") && text.contains("Ergebnis einer Auswertung"), "{text}");
    }

    /// Eine Datei, die zu einer laufenden Auswertung dazukommt, wird gelesen, berechnet und gezeichnet wie die anderen.
    #[test]
    fn neue_datei_uebernimmt_alles() {
        let t = tempfile::tempdir().unwrap();
        let files: Vec<PathBuf> = (1..=4)
            .map(|k| {
                let p = t.path().join(format!("probe{k}.csv"));
                let text = (0..200).fold(String::from("Zeit;Kraft;Weg\n"), |s, i| s + &format!("{i};{};{}\n", i * k, i % 7));
                std::fs::write(&p, text).unwrap();
                p
            })
            .collect();
        let mut r = Run::new(&files[..3]);
        let ids: Vec<u64> = r.app.open.iter().map(|o| o.doc.id).collect();
        r.until(|a| a.open.iter().all(|o| !o.fresh));
        // Einheit für alle drei, wie aus dem Fenster „Einlesen“
        let read = ReadAs::units_only(ids.clone(), &r.app.open[0].doc.view.fmt, vec![("Kraft".into(), "kN".into())]);
        r.app.remember_read(&read);
        r.app.apply_read(&read);
        // Berechnete Spalte in allen dreien
        let mut f = FormulaDialog::new(&r.app.open[0].doc, 1, ids.clone(), false);
        (f.text, f.name, f.place) = ("[Kraft] * 2".into(), "Doppelt".into(), Place::End);
        assert_eq!(r.app.add_formula(&f), Ok(3));
        // Kraft in allen dreien gezeichnet, gemeinsam geglättet
        r.app.mode = Mode::Chart;
        {
            let App { chart, open, .. } = &mut r.app;
            let docs: Vec<&Document> = open.iter().map(|o| &o.doc).collect();
            chart.join(&docs, ids[0], ids[1]);
            chart.join(&docs, ids[0], ids[2]);
            chart.toggle(&docs, ids[0], 1);
            chart.series.iter_mut().for_each(|s| s.steps = vec![Step::MovingAvg(5)]);
        }
        r.until(|a| !a.chart.busy() && a.open.iter().all(|o| !o.doc.calc_pending()));
        assert_eq!(r.app.chart.series.len(), 3);
        r.app.open_path(&files[3]);
        r.until(|a| a.open.len() == 4 && a.open.iter().all(|o| !o.fresh && o.doc.ready()) && !a.chart.busy());
        let o = &r.app.open[3];
        let v = &o.doc.view;
        let names: Vec<String> = (0..v.n_cols()).map(|c| v.col_name(c)).collect();
        assert_eq!(names, ["Zeit", "Kraft", "Weg", "Doppelt"]);
        assert_eq!(v.col_unit(1), "kN");
        let mine: Vec<_> = r.app.chart.series.iter().filter(|s| s.doc == o.doc.id).collect();
        assert!(mine.len() == 1 && mine[0].name == "Kraft" && mine[0].steps == vec![Step::MovingAvg(5)], "{}", mine.len());
        assert!(r.app.chart.targets(ids[0]).contains(&o.doc.id));
        r.until(|a| a.open[3].calc.is_none() && !a.open[3].doc.calc_pending());
        assert_eq!(r.app.open[3].doc.view.cell_number(5, 3), Some(32.0));
    }

    /// Auch lange Zeitangaben machen das Fenster nicht breiter als den Bildschirm.
    #[test]
    fn einlesen_passt_auf_den_bildschirm() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("zeit.csv");
        let text = (0..50).fold(String::from("Ein ziemlich langer Name für die Zeit;Wert\n"), |s, i| s + &format!("12.12.2026 08:00:{:02},000;{i}\n", i % 60));
        std::fs::write(&p, text).unwrap();
        let mut r = Run::new(&[p]);
        r.app.mode = Mode::Table;
        r.press("Einlesen");
        for _ in 0..8 {
            r.draw(vec![]);
        }
        r.picture();
        let b = r.texts.iter().rfind(|t| t.0 == "Anwenden").expect("Anwenden fehlt").1;
        let c = r.texts.iter().find(|t| t.0.starts_with("Trennzeichen")).expect("Trennzeichen fehlt").1;
        assert!(b.right() < 1280.0 && c.left() > 0.0, "{b:?} {c:?}");
    }

    /// Jedes Ankreuzfeld erklärt sich beim Überfahren, auch ein gesperrtes.
    #[test]
    fn ankreuzfelder_erklaeren_sich() {
        let (_t, mut r) = drawn();
        let hover = |r: &mut Run, text: &str, hint: &str| {
            (0..3).for_each(|_| r.draw(vec![]));
            let at = r.texts.iter().filter(|t| t.0 == text).min_by(|a, b| a.1.min.x.total_cmp(&b.1.min.x)).unwrap_or_else(|| panic!("„{text}“ fehlt")).1.center();
            (0..30).for_each(|k| r.draw(if k < 2 { vec![egui::Event::PointerMoved(at + egui::vec2(k as f32, 0.0))] } else { vec![] }));
            assert!(r.texts.iter().any(|t| t.0.contains(hint)), "„{text}“ ohne Erklärung");
        };
        hover(&mut r, "Kraft", "Zeichnet diese Spalte als Kurve");
        r.app.mode = Mode::Table;
        r.app.open_export();
        hover(&mut r, "Zeilen vor der Tabelle mitschreiben", "Angaben über der Tabelle");
        r.app.export.as_mut().unwrap().opts.enc = Enc::Cp1252;
        hover(&mut r, "Für Excel kennzeichnen (BOM)", "Nur bei UTF-8 nötig");
        // Kein Feld umgeht den Hinweis.
        for f in std::fs::read_dir("src/ui").unwrap().chain(std::fs::read_dir("src/ui/chart").unwrap()).chain(std::fs::read_dir("src/ui/surface").unwrap()) {
            let p = f.unwrap().path();
            if p.extension().is_some_and(|e| e == "rs") && !p.ends_with("kit.rs") {
                let text = std::fs::read_to_string(&p).unwrap();
                assert!(!text.contains(concat!("ui.check", "box(")) && !text.contains(concat!("Checkbox::", "new(")), "{p:?}");
            }
        }
    }

    /// Tauschen, andere Datei schließen und von Hand eintragen, ohne dass etwas hängen bleibt
    #[test]
    fn verknuepfen_tauschen_und_abbrechen() {
        let (_t, files) = sensor_and_machine();
        let mut r = Run::new(&files);
        r.app.mode = Mode::Table;
        r.press("Dateien\nverknüpfen");
        let (a, b) = r.app.link.as_ref().map(|l| (l.target, l.source)).unwrap();
        r.press("⇄  Ziel und Quelle tauschen");
        let l = r.app.link.as_ref().unwrap();
        assert!((l.target, l.source) == (b, a) && !l.search);
        r.until(|a| a.link.as_ref().is_some_and(|l| !l.busy()));
        r.press("Von Hand");
        r.app.close(a);
        (0..3).for_each(|_| r.draw(vec![]));
        assert!(r.app.link.is_none() && r.app.open.len() == 1);
    }

    /// Zeichnet die Spalte „Kraft“ beider Dateien.
    fn drawn() -> (tempfile::TempDir, Run) {
        let (t, files) = two_files();
        let mut r = Run::new(&files);
        r.app.mode = Mode::Chart;
        let App { chart, open, .. } = &mut r.app;
        let docs: Vec<&Document> = open.iter().map(|o| &o.doc).collect();
        docs.iter().for_each(|d| drop(chart.toggle(&docs, d.id, 1)));
        r.until(|a| !a.chart.busy());
        (t, r)
    }

    /// Jeder Befehl im Menüband des Diagramms bewirkt etwas.
    #[test]
    fn menueband_diagramm() {
        let (_t, mut r) = drawn();
        for t in ["Punkte", "Balken", "Histogramm", "Spektrum", "Linie", "Messpunkte", "Je Einheit", "Je Spalte", "Ein Bild"] {
            // Beide Kurven haben dieselbe Spalte und Einheit: Hier ändert sich nur der Schalter.
            r.works(t);
        }
        for (menu, item) in [("Achsen\n⏷", "Je Kurve"), ("Achsen\n⏷", "Je Datei"), ("Achsen\n⏷", "Je Einheit"), ("Optionen ⏷", "Nur X"), ("Optionen ⏷", "Frei")] {
            r.pick(menu, item);
        }
        for t in ["Ausschnitt", "Ausschnitt", "Tabelle", "Verschieben", "Verschieben", "Messen", "Punkte löschen"] {
            // „Tabelle“ heißt auch der Reiter; gemeint ist der Befehl, der zuletzt gezeichnet ist.
            r.works(t);
        }
        // So heißt auch der Bereich in der Seitenleiste; gemeint ist der Befehl.
        r.picture();
        r.texts.retain(|t| t.1.bottom() < 130.0);
        r.press_seen("Punkte löschen");
        assert!(r.app.chart.tool().is_none());
        // Das geteilte Fenster wieder schließen
        r.app.split = false;
        for t in ["Nullabgleich", "Nullabgleich", "Best-Fit …", "Abbrechen"] {
            r.works(t);
        }
        r.app.chart.series.iter_mut().for_each(|s| s.steps.clear());
        for (name, _) in crate::dsp::Step::ALL {
            let n = r.app.chart.series[0].steps.len();
            r.picture();
            r.press_seen("Filter ⏷");
            r.press(name);
            assert!(r.app.chart.series.iter().any(|s| s.steps.len() == n + 1), "{name}");
            r.app.chart.series.iter_mut().for_each(|s| s.steps.clear());
        }
    }

    #[test]
    fn best_fit_im_fenster_und_zurueck() {
        let (_t, mut r) = drawn();
        r.app.chart.fit_opts.scale = true;
        r.works("Best-Fit …");
        r.until(|a| !a.chart.busy());
        r.press("Anwenden");
        // Welche Datei zuerst geladen und damit Bezug ist, steht nicht fest.
        let fitted = r.app.chart.series[1].factor;
        assert!((fitted - 0.5).abs() < 0.01 || (fitted - 2.0).abs() < 0.01, "{fitted}");
        // Im Menüband gibt es zwei: Der linke geht schrittweise, der rechte nimmt alles zurück.
        r.picture();
        r.texts.retain(|t| t.1.left() > 600.0);
        r.press_seen("Rückgängig");
        assert_eq!(r.app.chart.series[1].factor, 1.0);
        assert!(!r.app.chart.displaced());
        r.picture();
        r.texts.retain(|t| t.1.left() < 600.0);
        r.press_seen("Rückgängig");
        assert_eq!(r.app.chart.series[1].factor, fitted);
    }

    #[test]
    fn menueband_tabelle_und_heatmap() {
        let (_t, files) = two_files();
        let mut r = Run::new(&files);
        for t in ["Einlesen", "Abbrechen", "Export", "Abbrechen", "Suchen", "Berechnete\nSpalte", "Abbrechen", "Spalte\nfiltern", "Abbrechen"] {
            r.works(t);
        }
        r.app.find.open = false;
        for (_, n) in SUMMARIES {
            r.pick("Kennwert-\nzeile ⏷", n);
        }
        r.works("Als\nDiagramm");
        for mode in [Mode::Heatmap, Mode::Solid] {
            r.app.mode = mode;
            r.until(|a| a.open.iter().any(|o| o.surface.is_some()));
            let own: &[&str] = if mode == Mode::Solid { &["Oben", "Vorne", "Seite", "Schräg"] } else { &["Gleicher\nMaßstab", "Gleicher\nMaßstab"] };
            for t in own.iter().copied().chain(["Alle Profile\nladen", "Minimum", "Maximum", "Abweichung", "Ebene", "Aus", "Ausreißer\nentfernen"]) {
                r.works(t);
            }
            r.press_key(egui::Key::Escape);
            r.app.open.iter_mut().for_each(|o| o.surface = None);
        }
    }

    /// Im Diagramm markierte Punkte verschwinden aus beiden Tabellen und kommen gemeinsam zurück.
    #[test]
    fn punkte_in_zwei_dateien_loeschen() {
        let (_t, files) = two_files();
        let mut r = Run::new(&files);
        r.app.mode = Mode::Chart;
        {
            let App { chart, open, .. } = &mut r.app;
            let docs: Vec<&Document> = open.iter().map(|o| &o.doc).collect();
            docs.iter().for_each(|d| drop(chart.toggle(&docs, d.id, 1)));
        }
        r.until(|a| !a.chart.busy());
        r.press("Punkte");
        r.until(|a| !a.chart.busy());
        r.press("Punkte löschen");
        assert_eq!(r.app.chart.tool(), Some(super::super::chart::Tool::Erase));
        for rows in [false, true] {
            r.app.chart.mark_rows(&[3, 4, 9]);
            r.press(if rows { "Zeilen löschen" } else { "Werte leeren" });
            for (i, k) in [(0, 10), (1, 20)] {
                assert_eq!(r.app.open[i].doc.view.n_rows(), if rows { 48 } else { 51 });
                // Zeile 0 ist der Kopf.
                assert_eq!(r.cell(i, 4, 1), if rows { (5 * k).to_string() } else { String::new() });
                assert_eq!(r.cell(i, 3, 1), (2 * k).to_string());
                assert_eq!(r.cell(i, 4, 0), if rows { "5" } else { "3" });
            }
            assert!(r.app.chart.marked().is_empty());
            let i = r.app.pos(r.app.active).unwrap();
            if rows {
                // Der Knopf in der Leiste unter dem Diagramm, nicht der im Menüband
                r.until(|a| !a.chart.busy());
                assert!(r.texts.iter().any(|t| t.0 == "Rückgängig" && t.1.top() > 700.0));
                r.texts.retain(|t| t.1.top() > 700.0);
                r.press_seen("Rückgängig");
            } else {
                r.app.undo(i);
            }
            assert!(!r.app.open.iter().any(|o| o.doc.dirty()), "ein Schritt zurück gilt für beide Dateien");
            assert_eq!([r.cell(0, 4, 1), r.cell(1, 4, 1)], ["30", "60"]);
            r.app.redo(i);
            assert!(r.app.open.iter().all(|o| o.doc.dirty()));
            r.app.undo(i);
            r.until(|a| !a.chart.busy());
        }
    }

    #[test]
    fn alle_dateien_schliessen() {
        let (_t, files) = two_files();
        let edit = |r: &mut Run| r.app.open.iter_mut().for_each(|o| o.doc.set_cells([(1, 1, "777".to_owned())]));
        let saved = || files.iter().filter(|f| std::fs::read_to_string(f).unwrap().contains("777")).count();
        // Ohne Änderungen kommt keine Frage.
        let mut r = Run::new(&files);
        r.press("✕  Alle schließen");
        assert!(r.app.open.is_empty() && r.app.confirm.is_none());

        let mut r = Run::new(&files);
        edit(&mut r);
        r.press("✕  Alle schließen");
        assert_eq!(r.app.open.len(), 2);
        r.press("Abbrechen");
        assert!(r.app.open.len() == 2 && r.app.confirm.is_none());
        r.press("✕  Alle schließen");
        r.press("Ohne Speichern schließen");
        assert!(r.app.open.is_empty());
        assert_eq!(saved(), 0);

        let mut r = Run::new(&files);
        edit(&mut r);
        r.press("✕  Alle schließen");
        r.press("Speichern und schließen");
        r.until(|a| a.open.is_empty());
        assert_eq!(saved(), 2);
        assert!(r.app.closing.is_empty());
    }

    #[test]
    fn stelle_der_berechneten_spalte() {
        assert_eq!([Place::Beside, Place::End, Place::Replace].map(|p| p.index(Some(2), 9)), [3, 9, 2]);
        // In einer anderen Datei kann die Ausgangsspalte fehlen.
        assert_eq!(Place::Beside.index(None, 9), 9);

        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("t.csv");
        std::fs::write(&p, "A;B;C\n1;2;3\n4;5;6\n").unwrap();
        let mut d = Document::open(&p).unwrap();
        d.wait_index();
        let at = Place::End.index(Some(0), d.view.n_cols());
        d.add_formula_col(at, "Summe", "", "[A] + [C]").unwrap();
        d.recalc();
        assert_eq!((d.view.n_cols(), d.view.col_name(3).as_str(), d.view.cell(2, 3).as_str()), (4, "Summe", "10"));
    }
}

#[cfg(test)]
mod abort_tests {
    use super::*;

    /// Wertet so viele Bilder aus, bis `done` gilt.
    fn run(app: &mut App, ctx: &Context, escape: bool, done: impl Fn(&App) -> bool) {
        for k in 0..2000 {
            let mut input = egui::RawInput { focused: true, time: Some(ctx.input(|i| i.time) + 0.05), ..Default::default() };
            if escape && k == 0 {
                let e = |pressed| egui::Event::Key { key: Key::Escape, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
                input.events = vec![e(true), e(false)];
            }
            let mut out = ctx.run_ui(input, |ui| {
                app.poll(ui.ctx());
                app.shortcuts(ui.ctx());
            });
            out.textures_delta.clear();
            if done(app) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("wird nicht fertig");
    }

    fn toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |t| t.0.as_str())
    }

    /// Eine Aufgabe, die erst endet, wenn sie abgebrochen wird.
    fn endless<T: Send + 'static>(end: T) -> Job<T> {
        Job::spawn("Test", move |p| {
            while !p.cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            end
        })
    }

    fn vorlage(n: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/daten").join(n)
    }

    #[test]
    fn andere_dateitypen_oeffnen_und_speichern() {
        let t = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut app = App::with(Settings::default(), None);
        // MATLAB fragt nach den Variablen.
        let src = t.path().join("v7.mat");
        std::fs::copy(vorlage("v7.mat"), &src).unwrap();
        let before = std::fs::read(&src).unwrap();
        app.open_path(&src);
        run(&mut app, &ctx, false, |a| a.opening.is_empty() && !a.choices.is_empty());
        let c = app.choices.remove(0);
        for o in c.origins() {
            app.open_origin(c.path.clone(), o);
        }
        run(&mut app, &ctx, false, |a| a.opening.is_empty() && a.open.iter().all(|o| o.doc.ready()));
        assert_eq!((app.open.len(), app.open[0].doc.view.n_data_rows()), (1, 100));
        // Dieselbe Auswahl öffnet keinen zweiten Reiter, die Datei selbst lässt sich nicht überschreiben.
        app.open_origin(c.path.clone(), c.origins().remove(0));
        assert!(app.opening.is_empty());
        let o = SaveOpts::like(&app.open[0].doc.view);
        app.start_save(0, src.clone(), o.clone(), true);
        assert!(app.saving.is_none() && toast(&app).contains("ursprüngliche Datei"), "{}", toast(&app));

        // Nach dem Speichern ist der Reiter eine gewöhnliche CSV mit demselben Inhalt.
        app.open[0].doc.set_cells([(1, 0, "42".to_owned())]);
        let (want, out) = (app.open[0].doc.view.cell(100, 1).to_string(), t.path().join(files::csv_name(&app.open[0].doc.name)));
        app.start_save(0, out.clone(), o, true);
        run(&mut app, &ctx, false, |a| a.saving.is_none() && a.open[0].doc.ready());
        let d = &app.open[0].doc;
        assert!(d.origin.is_none() && d.path == out && !d.dirty(), "{:?}", d.path);
        assert_eq!((d.view.cell(1, 0).as_ref(), d.view.cell(100, 1).to_string()), ("42", want));
        assert_eq!(std::fs::read(&src).unwrap(), before);

        // Eine Binärdatei fragt nach dem Aufbau, danach öffnen sich gleiche Dateien von selbst.
        let bin = t.path().join("a.bin");
        std::fs::write(&bin, (0..100).flat_map(|i| (i as f64).to_le_bytes()).collect::<Vec<u8>>()).unwrap();
        std::fs::copy(&bin, t.path().join("b.bin")).unwrap();
        app.open_path(&bin);
        run(&mut app, &ctx, false, |a| a.opening.is_empty() && !a.builds.is_empty());
        let b = app.builds.remove(0);
        app.settings.layouts.insert(files::extension(&b.path), b.layout.clone());
        app.open_path(&t.path().join("b.bin"));
        run(&mut app, &ctx, false, |a| a.opening.is_empty() && a.open.len() == 2 && a.open[1].doc.ready());
        assert_eq!(app.open[1].doc.view.cell(100, 0), "99");
        assert_eq!(files::csv_name("a.csv.gz"), "a.csv");
        assert_eq!(files::csv_name("m.xlsx · Blatt 1/2"), "m.xlsx - Blatt 1_2.csv");
    }

    #[test]
    fn escape_bricht_ab() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("t.csv");
        let text = (0..3000).fold("A;B\n".to_owned(), |s, i| s + &format!("{i};{}\n", i * 2));
        std::fs::write(&path, &text).unwrap();
        let ctx = Context::default();
        let mut app = App::with(Settings::default(), None);
        app.open_path(&path);
        run(&mut app, &ctx, false, |a| a.open.first().is_some_and(|o| o.doc.ready()));
        let id = app.active;

        // Ohne laufende Arbeit geschieht nichts.
        run(&mut app, &ctx, true, |_| true);
        assert_eq!((toast(&app), app.open.len()), ("", 1));

        app.find.job = Some((id, endless(None)));
        assert!(app.work().is_some());
        run(&mut app, &ctx, true, |_| true);
        assert!(app.work().is_none() && toast(&app).contains("Suche abgebrochen"), "{}", toast(&app));

        // Während einer Eingabe gehört Escape dem Eingabefeld.
        app.find.job = Some((id, endless(None)));
        app.bar.editing = true;
        run(&mut app, &ctx, true, |_| true);
        assert!(app.find.job.is_some());
        app.bar.editing = false;

        // Die vorderste Arbeit endet zuerst, die übrige läuft weiter.
        let job = endless(None);
        app.computing.push(Computing { doc: id, rev: 0, at: 0, replace: false, name: "N".into(), unit: String::new(), note: String::new(), job });
        run(&mut app, &ctx, true, |_| true);
        assert!(app.computing.is_empty() && app.find.job.is_some());
        run(&mut app, &ctx, true, |_| true);
        assert!(app.find.job.is_none());

        // Formeln ruhen nach dem Abbruch bis zur nächsten Änderung.
        app.open[0].doc.add_formula_col(2, "C", "", "[A] + [B]").unwrap();
        app.open[0].calc = Some((app.open[0].doc.revision, endless(None)));
        run(&mut app, &ctx, true, |_| true);
        for _ in 0..5 {
            run(&mut app, &ctx, false, |_| true);
        }
        assert!(app.open[0].calc.is_none() && app.open[0].doc.calc_pending());
        app.open[0].doc.set_cells([(1, 0, "5".to_owned())]);
        run(&mut app, &ctx, false, |a| !a.open[0].doc.calc_pending());
        assert_eq!(app.open[0].doc.view.cell(1, 2), "5");

        // Abgebrochenes Speichern lässt die Datei stehen.
        let (v, out) = (app.open[0].doc.view.clone(), path.clone());
        app.saving = Some(Job::spawn("Speichern", move |p| {
            while !p.cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            let result = save::save(&v, &out, &SaveOpts::like(&v), p).map_err(|e| e.to_string());
            SaveDone { doc: id, path: out, reopen: true, rev: 0, order: vec![], result }
        }));
        run(&mut app, &ctx, true, |a| a.saving.is_none());
        assert!(toast(&app).starts_with("Speichern abgebrochen"), "{}", toast(&app));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1, "Nebendatei blieb liegen");
    }
}
