//! Anwendungsrahmen: Dateien, Werkzeugleisten, Dialoge, Hintergrundaufgaben.

use super::chart::{Chart, Erase, MeasureOpts, Request, SnapOpts};
use auswertung::{Evaluation, Made, Recipe, Restore, SaveCheck};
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
use crate::core::save::{self, Out, SaveOpts};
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

mod auswertung;
mod dialoge;
mod foto;
mod leisten;
mod spalten;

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
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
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

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    /// Für die Auswertungsdatei
    made: Option<Recipe>,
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
    /// In dieser Sitzung berechnete und gefilterte Spalten, für die Auswertungsdatei
    made: Vec<Made>,
    /// Auswertung, die geöffnet wird, sobald alle Dateien zu sind: Name, Ordner, Inhalt
    pending_eval: Option<(String, PathBuf, Evaluation)>,
    restore: Option<Restore>,
    eval_check: Option<SaveCheck>,
    /// Spalten entstehen aus einer Auswertung neu und werden nicht noch einmal für andere Dateien gemerkt.
    replaying: bool,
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
        if i > 0 && (s.len() - i).is_multiple_of(3) {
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
            made: vec![],
            pending_eval: None,
            restore: None,
            eval_check: None,
            replaying: false,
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
        if auswertung::is_evaluation(&p) {
            if self.restore.is_some() || self.pending_eval.is_some() {
                self.fail("Es wird gerade eine Auswertung geöffnet. Bitte warte, bis sie fertig ist.");
            } else {
                self.open_evaluation(&p);
            }
            return;
        }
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
            .add_filter("Messdaten und Auswertungen", &[&source::TEXT_EXT[..], &source::OTHER_EXT[..], &[auswertung::EXT]].concat())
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
        self.made.retain(|m| m.doc != id);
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
        if path == d.path && (d.origin.is_some() || opts.out != Out::Csv) {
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
            Poll::Ready((p, Ok(Opened::Choose(..) | Opened::Layout))) if self.restore_failed(&p, "Aufbau unbekannt") => false,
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
                let ours = self.restore_opened(&doc);
                let mut o = Open::new(*doc);
                // Was zur Auswertung gehört, kommt aus ihr und nicht von Dateien mit gleichem Kopf.
                o.fresh = !ours;
                self.open.push(o);
                false
            }
            Poll::Ready((p, Err(e))) if self.restore_failed(&p, &e) => false,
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
                    if let Some(recipe) = c.made {
                        let virt = self.open[i].doc.view.virt.len() as u32 - 1;
                        self.made.push(Made { doc: c.doc, virt, note: c.note.clone(), recipe });
                    }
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
        let mut found: HashMap<u64, ReadAs> = first
            .filter_map(|o| {
                let id = o.doc.id;
                // Dateien einer Auswertung werden so gelesen, wie sie dort beschrieben sind.
                let from = self.restore.as_ref().filter(|r| r.owns(id)).map(|r| r.profile(id).map(|p| p.read_as(id)));
                Some((id, from.unwrap_or_else(|| self.read_for(&o.doc))?))
            })
            .collect();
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
        self.poll_restore();
        // Sicherungen, die beim Speichern noch gesperrt waren
        self.leftovers.retain(|p| p.exists() && std::fs::remove_file(p).is_err());
        self.updater.poll();

        while let Ok(img) = self.shots.1.try_recv() {
            self.export_image(&img, ctx.pixels_per_point());
        }
        let busy = !self.opening.is_empty()
            || self.restore.is_some()
            || self.pending_eval.is_some()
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
            if let Some(a) = self.open.iter().map(|o| &o.doc).find(|a| a.id == *src && a.id != d.id && a.ready())
                && like(a)
            {
                return Some(p.read_as(d.id));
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
        if let Some(i) = self.pos(self.active)
            && !self.find.text.is_empty()
        {
            let (r, c) = self.open[i].table.cursor;
            let n = self.open[i].doc.view.n_cols();
            self.find.wrapped = false;
            self.start_find(i, if c + 1 < n { (r, c + 1) } else { (r + 1, 0) });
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
        if let (None, Some(i)) = (what, i)
            && self.open[i].calc.take().is_some()
        {
            self.open[i].calc_off = Some(self.open[i].doc.revision);
            what = Some("Formeln abgebrochen. Sie rechnen nach der nächsten Änderung weiter oder über „Formeln rechnen“ unten.");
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
        if let Some((s, t)) = ui.data(|d| d.get_temp::<Cached>(key))
            && s == state
        {
            return t;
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

    fn open_link(&mut self) {
        let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
        self.link = Link::new(&docs, self.active);
        if self.link.is_none() {
            self.fail("Öffne zuerst beide Dateien, die du verknüpfen willst.");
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

    /// Neue Dateien gleichen Aufbaus werden in dieser Sitzung genauso gelesen.
    fn remember_read(&mut self, read: &ReadAs) {
        for t in &read.targets {
            if let Some(o) = self.open.iter().find(|o| o.doc.id == *t)
                && let Some(sig) = &o.signature
            {
                self.reads.retain(|r| r.0 != *t);
                self.reads.push((*t, sig.clone(), read.profile(&o.doc.detected)));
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
        if !ctx.text_edit_focused()
            && let Some(i) = self.pos(self.active)
        {
            if hit(Modifiers::COMMAND, Key::Z) {
                self.undo(i);
            }
            if hit(Modifiers::COMMAND, Key::Y) || hit(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) {
                self.redo(i);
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
            if let Some(Request::AddColumn { doc, name, unit, vals, note }) = req.inner
                && let Some(i) = self.pos(doc)
            {
                let d = &mut self.open[i].doc;
                let n = d.view.n_cols();
                d.put_column(n, false, &name, &unit, Some(&vals));
                d.note_last(1, &note);
                self.say(format!("Spalte „{name}“ am Tabellenende angefügt. Speichern nicht vergessen."));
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
        if matches!(self.mode, Mode::Heatmap | Mode::Solid)
            && let Some(o) = self.pos(self.active).map(|i| &mut self.open[i])
            && let Some(s) = &mut o.surface
        {
            s.windows(&ctx, &o.doc);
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
mod abort_tests;
#[cfg(test)]
mod tests;
