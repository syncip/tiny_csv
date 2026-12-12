//! Anwendungsrahmen: Dateien, Werkzeugleisten, Dialoge, Hintergrundaufgaben.

use super::chart::{Chart, Request};
use super::gpu::Renderer;
use super::import::{self, Import, Profile, ReadAs};
use super::surface::Surface;
use super::table::{self, Action, TableState};
use crate::core::calc::{self, Names, Results};
use crate::core::detect::Enc;
use crate::core::doc::Document;
use crate::core::job::{Job, Poll};
use crate::core::save::{self, SaveOpts};
use crate::core::view::{Axis, ColSrc, ColType, Data, Rule};
use crate::dsp::{self, Step};
use crate::update::Updater;
use eframe::egui::{self, Align, Color32, ComboBox, Context, Key, KeyboardShortcut, Layout, Modifiers, RichText, Ui};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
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
    /// Gemerkte Einleseeinstellungen je Aufbau
    profiles: HashMap<String, Profile>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { recent: vec![], auto_update: true, profiles: HashMap::new() }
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
    calc: Option<(u64, Job<Option<Results>>)>,
}

impl Open {
    fn new(doc: Document) -> Self {
        Self { doc, table: TableState::default(), surface: None, signature: None, types: None, calc: None }
    }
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

struct FormulaDialog {
    doc: u64,
    col: usize,
    text: String,
    name: String,
    replace: bool,
    /// Dateien, in denen die Spalte entsteht
    files: HashSet<u64>,
    error: Option<String>,
}

struct FilterDialog {
    doc: u64,
    col: usize,
    steps: Vec<Step>,
    rate: Option<f64>,
    replace: bool,
    /// Dateien, in denen die Spalte entsteht
    files: HashSet<u64>,
    error: Option<String>,
}

/// Läuft im Hintergrund und wird als Spalte eingesetzt.
struct Computing {
    doc: u64,
    rev: u64,
    at: usize,
    replace: bool,
    name: String,
    unit: String,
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
    col_filter: String,

    opening: Vec<Job<(PathBuf, Result<Document, String>)>>,
    saving: Option<Job<SaveDone>>,
    computing: Vec<Computing>,
    leftovers: Vec<PathBuf>,

    export: Option<ExportDialog>,
    formula: Option<FormulaDialog>,
    filter: Option<FilterDialog>,
    bar: FormulaBar,
    import: Option<Import>,
    find: FindBar,
    confirm: Option<Confirm>,
    about: bool,
    quit: bool,
    toast: Option<(String, bool, Instant)>,
    shots: (mpsc::Sender<Arc<egui::ColorImage>>, mpsc::Receiver<Arc<egui::ColorImage>>),
    budget: usize,
    /// Nur für automatische Bildschirmfotos (`--foto`)
    script: Option<Script>,
}

pub struct Script {
    pub out: PathBuf,
    pub mode: String,
    pub frames: u32,
}

/// Windows-Schriften: vertrautes Bild und vollständige Symbole. Fehlen sie, gilt die eingebaute Schrift.
fn fonts(ctx: &Context) {
    let dir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
    let mut f = egui::FontDefinitions::default();
    for (file, family, first) in [
        ("segoeui.ttf", egui::FontFamily::Proportional, true),
        ("consola.ttf", egui::FontFamily::Monospace, true),
        ("seguisym.ttf", egui::FontFamily::Proportional, false),
        ("seguisym.ttf", egui::FontFamily::Monospace, false),
    ] {
        let Ok(bytes) = std::fs::read(dir.join(file)) else { continue };
        f.font_data.insert(file.to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
        let list = f.families.entry(family).or_default();
        list.insert(if first { 0 } else { list.len().min(1) }, file.to_owned());
    }
    ctx.set_fonts(f);
}

fn style(ctx: &Context) {
    fonts(ctx);
    ctx.set_theme(egui::ThemePreference::System);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(7.0, 6.0);
        s.spacing.button_padding = egui::vec2(8.0, 4.0);
        s.interaction.tooltip_delay = 0.3;
    });
    ctx.style_mut_of(egui::Theme::Light, |s| {
        s.visuals.panel_fill = Color32::from_gray(249);
        s.visuals.extreme_bg_color = Color32::WHITE;
        s.visuals.faint_bg_color = Color32::from_gray(241);
        s.visuals.selection.bg_fill = Color32::from_rgb(0x84, 0xb9, 0xf3);
        s.visuals.hyperlink_color = Color32::from_rgb(0x17, 0x57, 0xac);
    });
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.visuals.panel_fill = Color32::from_gray(25);
        s.visuals.extreme_bg_color = Color32::from_gray(17);
        s.visuals.faint_bg_color = Color32::from_gray(34);
        s.visuals.selection.bg_fill = Color32::from_rgb(0x1b, 0x64, 0xbe);
        s.visuals.hyperlink_color = Color32::from_rgb(0x6a, 0xab, 0xf1);
    });
}

fn delim_name(d: u8) -> &'static str {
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
    ComboBox::from_id_salt(id).selected_text(delim_name(*d)).show_ui(ui, |ui| {
        for x in crate::core::detect::DELIMS {
            ui.selectable_value(d, x, delim_name(x));
        }
    });
}

pub(super) fn decimal_combo(ui: &mut Ui, id: &str, d: &mut u8) {
    let name = |d| if d == b',' { "Komma 1,5" } else { "Punkt 1.5" };
    ComboBox::from_id_salt(id).selected_text(name(*d)).show_ui(ui, |ui| {
        ui.selectable_value(d, b',', name(b','));
        ui.selectable_value(d, b'.', name(b'.'));
    });
}

pub(super) fn enc_combo(ui: &mut Ui, id: &str, e: &mut Enc) {
    let name = |e| if e == Enc::Utf8 { "UTF-8" } else { "ANSI (Windows-1252)" };
    ComboBox::from_id_salt(id).selected_text(name(*e)).show_ui(ui, |ui| {
        for x in [Enc::Utf8, Enc::Cp1252] {
            ui.selectable_value(e, x, name(x));
        }
    });
}

fn size_text(b: u64) -> String {
    let (v, u) = match b {
        0..1_000 => return format!("{b} Byte"),
        1_000..1_000_000 => (b as f64 / 1e3, "kB"),
        1_000_000..1_000_000_000 => (b as f64 / 1e6, "MB"),
        _ => (b as f64 / 1e9, "GB"),
    };
    format!("{v:.1} {u}").replace('.', ",")
}

fn thousands(n: u64) -> String {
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
        style(&cc.egui_ctx);
        let settings: Settings = cc.storage.and_then(|s| eframe::get_value(s, "einstellungen")).unwrap_or_default();
        let mut sys = sysinfo::System::new().ok();
        let total = sys.as_mut().map_or(16_000_000_000, |s| {
            s.refresh_memory();
            s.total_memory()
        });
        // Übersicht braucht 12 Byte je Zelle: höchstens rund 1,5 % des Arbeitsspeichers.
        let budget = (total / 1000) as usize;
        let mut app = Self {
            open: vec![],
            active: 0,
            mode: Mode::Table,
            chart: Chart::default(),
            split: false,
            gpu: None,
            updater: Updater::default(),
            settings,
            col_filter: String::new(),
            opening: vec![],
            saving: None,
            computing: vec![],
            leftovers: vec![],
            export: None,
            formula: None,
            filter: None,
            bar: FormulaBar::default(),
            import: None,
            find: FindBar::default(),
            confirm: None,
            about: false,
            quit: false,
            toast: None,
            shots: mpsc::channel(),
            budget: budget.clamp(8_000_000, 64_000_000),
            script,
        };
        if app.settings.auto_update && app.script.is_none() {
            app.updater.check();
        }
        for f in files {
            app.open_path(&f);
        }
        app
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
        if let Some(o) = self.open.iter().find(|o| o.doc.path == p) {
            self.active = o.doc.id;
            return;
        }
        self.opening.push(Job::spawn(format!("Öffne {}", p.display()), move |_| {
            let d = Document::open(&p).map_err(|e| e.to_string());
            (p, d)
        }));
    }

    fn open_dialog(&mut self) {
        let mut d = rfd::FileDialog::new().add_filter("Messdaten", &["csv", "tsv", "txt", "dat", "asc", "log"]).add_filter("Alle Dateien", &["*"]);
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

    fn start_save(&mut self, i: usize, path: PathBuf, opts: SaveOpts) {
        let d = &self.open[i].doc;
        if self.saving.is_some() || !d.ready() {
            self.fail("Bitte warte, bis die laufende Aufgabe fertig ist.");
            return;
        }
        if d.calc_pending() {
            self.fail("Die Formeln werden noch gerechnet. Bitte gleich noch einmal speichern.");
            return;
        }
        let (v, id, rev) = (d.view.clone(), d.id, d.revision);
        let plain = opts.rows.is_none() && opts.cols.is_none() && opts.step == 1 && opts.meta;
        let reopen = path == d.path;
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

    fn save_active(&mut self) {
        if let Some(i) = self.pos(self.active) {
            let d = &self.open[i].doc;
            if d.dirty() {
                let (p, o) = (d.path.clone(), SaveOpts::like(&d.view));
                self.start_save(i, p, o);
            }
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
            Poll::Ready((p, Ok(doc))) => {
                self.active = doc.id;
                self.settings.recent.retain(|r| *r != p);
                self.settings.recent.insert(0, p);
                self.settings.recent.truncate(12);
                self.open.push(Open::new(doc));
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
                self.fail("Speichern ist fehlgeschlagen. Das Original ist unverändert.");
            }
            _ => {}
        }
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
        for o in &mut self.open {
            if !o.doc.ready() {
                continue;
            }
            o.doc.index_job = None;
            if o.signature.is_none() {
                let sig = import::signature(&o.doc);
                if let Some(p) = self.settings.profiles.get(&sig) {
                    let r = p.read_as(o.doc.id);
                    o.doc.set_format(r.format_for(&o.doc.view.fmt));
                    o.types = Some(r.types);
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
            if o.doc.calc_pending() && o.calc.is_none() {
                let v = o.doc.view.clone();
                o.calc = Some((o.doc.revision, Job::spawn("Formeln", move |p| calc::run(v, p))));
            }
        }
        // Sicherungen, die beim Speichern noch gesperrt waren
        self.leftovers.retain(|p| p.exists() && std::fs::remove_file(p).is_err());
        self.updater.poll();

        while let Ok(img) = self.shots.1.try_recv() {
            self.export_image(&img, ctx.pixels_per_point());
        }
        let busy = !self.opening.is_empty()
            || self.saving.is_some()
            || !self.computing.is_empty()
            || self.find.job.is_some()
            || self.chart.busy()
            || self.updater.busy()
            || self.open.iter().any(|o| !o.doc.ready() || o.calc.is_some());
        if busy {
            ctx.request_repaint_after(Duration::from_millis(30));
        } else if !self.leftovers.is_empty() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn saved(&mut self, s: SaveDone) {
        let name = s.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match s.result {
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
                    self.open[i].doc.mark_saved(s.rev);
                    self.say(format!("{name} gespeichert. In der Datei stehen die Ergebnisse, die Formeln bleiben bis zum Schließen aktiv."));
                    return;
                }
                if formulas {
                    self.say(format!("{name} gespeichert. Die Formeln wurden dabei zu festen Werten."));
                }
                let fmt = self.open[i].doc.view.fmt.clone();
                let types = self.open[i].doc.view.types.clone();
                match Document::open(&s.path) {
                    Ok(mut d) => {
                        d.set_format(fmt);
                        let pos = |c: &ColSrc| s.order.iter().position(|o| o == c).map(|i| ColSrc::Orig(i as u32));
                        d.set_types(types.iter().filter_map(|(c, k)| Some((pos(c)?, Some(k.clone())))));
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

    fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let cur = self.pos(self.active);
            let (dirty, undo, redo, ready) = cur.map_or((false, false, false, false), |i| {
                let d = &self.open[i].doc;
                (d.dirty(), d.can_undo(), d.can_redo(), d.ready())
            });
            let idle = self.saving.is_none();
            ui.menu_button("Datei ⏷", |ui| {
                if ui.add(egui::Button::new("📂 Öffnen …").shortcut_text("Strg+O")).clicked() {
                    self.open_dialog();
                }
                let recent = self.settings.recent.clone();
                if !recent.is_empty() {
                    ui.menu_button("Zuletzt geöffnet", |ui| {
                        for p in recent {
                            let n = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                            if ui.button(n).on_hover_text(p.display().to_string()).clicked() {
                                self.open_path(&p);
                            }
                        }
                    });
                }
                ui.separator();
                if ui.add_enabled(dirty && idle && ready, egui::Button::new("💾 Speichern").shortcut_text("Strg+S")).clicked() {
                    self.save_active();
                }
                let hint = "Speichern unter, anderes Format oder nur ein Ausschnitt";
                if ui.add_enabled(cur.is_some() && idle && ready, egui::Button::new("Exportieren …")).on_hover_text(hint).clicked() {
                    self.open_export();
                }
                if ui.add_enabled(cur.is_some() && self.mode != Mode::Table, egui::Button::new("🖼 Ansicht als Bild …")).clicked() {
                    self.request_image(ui.ctx());
                }
            });
            ui.menu_button("Daten ⏷", |ui| {
                let hint = "Kopfzeile, Datenbeginn, Trennzeichen, Dezimaltrenner, Datums- und Zeitformate";
                if ui.add_enabled(ready, egui::Button::new("⚙ Einlesen …")).on_hover_text(hint).clicked() {
                    self.open_import(None);
                }
                if ui.add_enabled(ready, egui::Button::new("➕ Berechnete Spalte …")).clicked() {
                    let o = &self.open[cur.unwrap()];
                    self.formula = Some(FormulaDialog::new(&o.doc, o.table.cursor.1, self.chart.targets(o.doc.id)));
                }
                if ui.add_enabled(ready, egui::Button::new("🔍 Suchen und ersetzen").shortcut_text("Strg+F")).clicked() {
                    (self.find.open, self.find.focus) = (true, true);
                }
            });
            ui.separator();
            if ui.button("📂").on_hover_text("Öffnen (Strg+O), oder Dateien ins Fenster ziehen").clicked() {
                self.open_dialog();
            }
            if ui.add_enabled(dirty && idle && ready, egui::Button::new("💾")).on_hover_text("Speichern (Strg+S)").clicked() {
                self.save_active();
            }
            if ui.add_enabled(undo, egui::Button::new("↩")).on_hover_text("Rückgängig (Strg+Z)").clicked() {
                self.open[cur.unwrap()].doc.undo();
            }
            if ui.add_enabled(redo, egui::Button::new("↪")).on_hover_text("Wiederholen (Strg+Y)").clicked() {
                self.open[cur.unwrap()].doc.redo();
            }
            ui.separator();
            for (m, n) in [(Mode::Table, "Tabelle"), (Mode::Chart, "Diagramm"), (Mode::Heatmap, "Heatmap"), (Mode::Solid, "3D")] {
                if ui.selectable_label(self.mode == m, RichText::new(n).strong()).clicked() {
                    self.mode = m;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let dark = ui.visuals().dark_mode;
                if ui.button(if dark { "☀" } else { "🌙" }).on_hover_text("Hell/Dunkel").clicked() {
                    ui.ctx().set_theme(if dark { egui::Theme::Light } else { egui::Theme::Dark });
                }
                if ui.button("ℹ").on_hover_text("Info und Updates").clicked() {
                    self.about = true;
                }
                if let Some(b) = self.updater.badge() {
                    if ui.button(RichText::new(b).strong()).clicked() {
                        self.about = true;
                    }
                }
            });
        });
    }

    fn tabs(&mut self, ui: &mut Ui) {
        let mut close = None;
        egui::ScrollArea::horizontal().show(ui, |ui| {
            ui.horizontal(|ui| {
                for o in &self.open {
                    let d = &o.doc;
                    let name = if d.dirty() { format!("{} ●", d.name) } else { d.name.clone() };
                    let r = ui.selectable_label(d.id == self.active, name).on_hover_text(d.path.display().to_string());
                    if r.clicked() {
                        self.active = d.id;
                    }
                    if r.middle_clicked() || ui.small_button("✕").on_hover_text("Schließen").clicked() {
                        close = Some(d.id);
                    }
                    ui.add_space(6.0);
                }
            });
        });
        if let Some(id) = close {
            self.request_close(id);
        }
    }

    fn find_bar(&mut self, ui: &mut Ui) {
        let Some(i) = self.pos(self.active) else { return };
        ui.horizontal_wrapped(|ui| {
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
            ui.checkbox(&mut self.find.case, "Groß/klein");
            ui.separator();
            ui.label("Ersetzen durch");
            ui.add(egui::TextEdit::singleline(&mut self.find.replace).desired_width(130.0));
            ui.checkbox(&mut self.find.whole, "nur ganze Zelle");
            let col = self.open[i].table.cursor.1;
            let name = self.open[i].doc.view.col_name(col);
            ui.checkbox(&mut self.find.only_col, format!("nur in „{name}“"));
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
            if ui.small_button("✕").clicked() {
                self.find.open = false;
            }
        });
    }

    fn status(&mut self, ui: &mut Ui) {
        let mut import = false;
        ui.horizontal(|ui| {
            if let Some(i) = self.pos(self.active) {
                let o = &self.open[i];
                let (v, f) = (&o.doc.view, &o.doc.view.fmt);
                let t = format!(
                    "{} · {} · Dezimal{} · {}",
                    if f.enc == Enc::Utf8 { "UTF-8" } else { "ANSI" },
                    delim_name(f.delim),
                    if f.decimal == b',' { "komma" } else { "punkt" },
                    f.header_row.map_or("ohne Kopfzeile".into(), |h| format!("Kopf in Zeile {}, Daten ab {}", h + 1, f.data_start + 1)),
                );
                if ui.button(t).on_hover_text("Einlesemenü öffnen").clicked() {
                    import = true;
                }
                ui.label(format!("{} Zeilen × {} Spalten · {}", thousands(v.n_rows()), thousands(v.n_cols() as u64), size_text(o.doc.size)));
                if self.mode == Mode::Table {
                    let (r, c) = o.table.selection();
                    let (nr, nc) = (r.end - r.start, c.len() as u64);
                    if nr * nc > 1 {
                        ui.separator();
                        ui.label(self.selection_stats(ui, i));
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let bar = |ui: &mut Ui, name: &str, f: f32| {
                    ui.add(egui::ProgressBar::new(f).desired_width(120.0).show_percentage());
                    ui.label(name);
                };
                if let Some(j) = &self.saving {
                    if ui.small_button("Abbrechen").clicked() {
                        j.progress.cancel();
                    }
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
                if !self.opening.is_empty() {
                    ui.spinner();
                }
            });
        });
        if import {
            self.open_import(None);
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
        let vals: Vec<f64> = r
            .flat_map(|r| c.clone().map(move |c| (r, c)))
            .filter_map(|(r, c)| crate::core::parse::parse_num(v.cell(r, c).as_bytes(), v.fmt.decimal))
            .filter(|v| v.is_finite())
            .collect();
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
        if docs.len() < 2 {
            ui.label(RichText::new(&d.name).weak());
        }
        let mut missing = vec![];
        let n = d.view.n_cols();
        // Breite Dateien: Namen nur für sichtbare Einträge bilden.
        let name = |c: usize| {
            let u = d.view.col_unit(c);
            if u.is_empty() { d.view.col_name(c) } else { format!("{} [{u}]", d.view.col_name(c)) }
        };
        super::section(ui, "x", "X-Achse", true, |ui| {
            if d.ready() {
                let mut x = self.chart.x_of(&docs, d);
                if super::axis_picker(ui, "diagramm", &d.view, &mut x, "Zeilennummer") {
                    missing = self.chart.set_x(&docs, d.id, x);
                }
            }
        });
        let mut toggle = None;
        super::section(ui, "y", "Y-Werte", true, |ui| {
            ui.add(egui::TextEdit::singleline(&mut self.col_filter).hint_text("Filtern …").desired_width(f32::INFINITY));
            let f = self.col_filter.to_lowercase();
            let list: Vec<usize> =
                if f.is_empty() { (0..n).collect() } else { (0..n).filter(|&c| name(c).to_lowercase().contains(&f)).take(5000).collect() };
            let h = ui.spacing().interact_size.y;
            egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, h, list.len(), |ui, r| {
                for &c in &list[r] {
                    let mut on = self.chart.has(d.id, d.view.col_src(c));
                    if ui.checkbox(&mut on, name(c)).changed() {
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
    }

    fn table_ui(&mut self, ui: &mut Ui) {
        let Some(i) = self.pos(self.active) else { return };
        egui::Panel::top("formelzeile").show(ui, |ui| self.formula_bar(ui, i));
        let o = &mut self.open[i];
        let actions = table::show(ui, &mut o.doc, &mut o.table);
        for a in actions {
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
                Action::Formula(c) => self.formula = Some(FormulaDialog::new(d, c, self.chart.targets(d.id))),
                Action::Heatmap(rows, cols) => {
                    let o = &mut self.open[i];
                    let s = o.surface.get_or_insert_with(|| Surface::new(&o.doc));
                    match s.set_range(&o.doc, &super::surface::range_text(&rows, &cols)) {
                        Ok(()) => self.mode = Mode::Heatmap,
                        Err(e) => self.fail(e),
                    }
                }
                Action::Filter(col) => {
                    self.filter = Some(FilterDialog::new(d.id, col, self.chart.targets(d.id)));
                }
                Action::Import(c) => self.open_import(c),
                Action::Reparsed => self.chart.reparsed(d),
                Action::Error(m) => self.fail(m),
                Action::Message(m) => self.say(m),
            }
        }
    }

    /// Zellname, Formel oder Inhalt der aktiven Zelle und die Rechenwerkzeuge.
    fn formula_bar(&mut self, ui: &mut Ui, i: usize) {
        let o = &mut self.open[i];
        let cell = (o.table.cursor.0, o.table.cursor.1);
        let cols = o.table.selection().1;
        let d = &mut o.doc;
        if d.view.n_cols() == 0 || d.view.n_rows() == 0 {
            return;
        }
        let in_col = cell.0 >= d.view.fmt.data_start && !d.view.is_edited(cell.0, cell.1);
        let (mut column, mut filter, mut summary) = (false, false, None);
        let mut error = None;
        ui.horizontal(|ui| {
            ui.add_sized([62.0, 20.0], egui::Label::new(RichText::new(format!("{}{}", calc::letters(cell.1), cell.0 + 1)).strong()));
            let own = d.cell_formula(cell.0, cell.1).map(|f| (f.0, f.1.map(str::to_owned)));
            let of_col = if own.is_none() && in_col { d.column_formula(cell.1).map(|f| (f.0, f.1.map(str::to_owned))) } else { None };
            let at = (d.id, cell.0, cell.1);
            let is_col = of_col.is_some();
            let cur = own.or(of_col);
            let shown = cur.as_ref().map_or_else(|| d.view.cell(cell.0, cell.1), |f| f.0.clone());
            if !self.bar.editing || self.bar.at != at {
                self.bar = FormulaBar { at, text: shown.clone(), editing: false };
            }
            if is_col {
                ui.label(RichText::new("Spaltenformel").weak()).on_hover_text("Gilt für alle Zeilen dieser Spalte");
            }
            ui.menu_button("fx", |ui| {
                if let Some(t) = function_menu(ui) {
                    if !self.bar.text.starts_with('=') {
                        self.bar.text = "=".into();
                    }
                    self.bar.text += &t;
                    self.bar.editing = true;
                }
            })
            .response
            .on_hover_text("Funktionen. Eine Formel beginnt mit =, z. B. =MITTELWERT(B22:B100) oder =MAX([Spaltenname]).");
            let w = (ui.available_width() - 470.0).max(160.0);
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
            if let Some(e) = cur.and_then(|f| f.1) {
                ui.colored_label(ui.visuals().error_fg_color, "⚠").on_hover_text(e);
            }
            column = ui.button("➕ Berechnete Spalte").on_hover_text("Neue Spalte aus einer Formel, z. B. [Kraft] * 2").clicked();
            filter = ui.button("∿ Filtern").on_hover_text("Glättet oder filtert die Spalte der aktiven Zelle").clicked();
            ui.menu_button("Σ Kennwertzeile", |ui| {
                ui.label(RichText::new(if cols.len() > 1 { "Für die markierten Spalten" } else { "Für alle Zahlenspalten" }).weak());
                for (f, n) in [
                    ("SUMME", "Summe"),
                    ("MITTELWERT", "Mittelwert"),
                    ("MIN", "Minimum"),
                    ("MAX", "Maximum"),
                    ("SPANNE", "Spanne"),
                    ("MEDIAN", "Median"),
                    ("STABW", "Standardabweichung"),
                    ("EFFEKTIVWERT", "Effektivwert"),
                    ("ANZAHL", "Anzahl"),
                ] {
                    if ui.button(n).clicked() {
                        summary = Some((f, n));
                    }
                }
            })
            .response
            .on_hover_text("Fügt direkt über den Daten eine Zeile ein, die den Kennwert je Spalte berechnet.");
        });
        if let Some(e) = error {
            self.fail(e);
        }
        let o = &mut self.open[i];
        if column {
            self.formula = Some(FormulaDialog::new(&o.doc, cell.1, self.chart.targets(o.doc.id)));
        }
        if filter {
            self.filter = Some(FilterDialog::new(o.doc.id, cell.1, self.chart.targets(o.doc.id)));
        }
        if let Some((f, n)) = summary {
            let list: Vec<usize> = if cols.len() > 1 { cols.collect() } else { (0..o.doc.view.n_cols()).collect() };
            match if list.len() > 500 { Err("Markiere höchstens 500 Spalten.".into()) } else { o.doc.add_summary(f, n, &list) } {
                Ok(row) => {
                    o.table.go_to((row, cell.1));
                    self.say(format!("Zeile „{n}“ über den Daten eingefügt."));
                }
                Err(e) => self.fail(e),
            }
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
        self.export_dialog(ctx);
        self.formula_dialog(ctx);
        self.filter_dialog(ctx);
        self.import_dialog(ctx);
        self.about_dialog(ctx);
        self.confirm_dialog(ctx);
    }

    fn export_dialog(&mut self, ctx: &Context) {
        let Some(mut e) = self.export.take() else { return };
        let Some(i) = self.pos(e.doc) else { return };
        let (nr, nc) = (self.open[i].doc.view.n_data_rows().max(1), self.open[i].doc.view.n_cols());
        let (mut keep, mut go) = (true, false);
        window("Exportieren").open(&mut keep).show(ctx, |ui| {
            egui::Grid::new("export").num_columns(2).show(ui, |ui| {
                ui.label("Trennzeichen");
                delim_combo(ui, "ed", &mut e.opts.delim);
                ui.end_row();
                ui.label("Dezimaltrenner");
                decimal_combo(ui, "ez", &mut e.opts.decimal);
                ui.end_row();
                ui.label("Kodierung");
                enc_combo(ui, "ek", &mut e.opts.enc);
                ui.end_row();
                ui.label("");
                ui.add_enabled(e.opts.enc == Enc::Utf8, egui::Checkbox::new(&mut e.opts.bom, "Für Excel kennzeichnen (BOM)"));
                ui.end_row();
                ui.label("Metadaten");
                ui.checkbox(&mut e.opts.meta, "Zeilen vor der Tabelle mitschreiben");
                ui.end_row();
                ui.label("Datenzeilen");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut e.all_rows, "alle");
                    ui.add_enabled_ui(!e.all_rows, |ui| {
                        ui.add(super::num(&mut e.rows.0).range(1..=nr));
                        ui.label("bis");
                        ui.add(super::num(&mut e.rows.1).range(e.rows.0..=nr));
                    });
                });
                ui.end_row();
                ui.label("Ausdünnen");
                ui.horizontal(|ui| {
                    ui.label("jede");
                    ui.add(super::num(&mut e.opts.step).range(1..=1_000_000));
                    ui.label(". Zeile");
                });
                ui.end_row();
                ui.label("Spalten");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut e.all_cols, "alle");
                    ui.add_enabled_ui(!e.all_cols, |ui| {
                        ui.add(super::num(&mut e.cols.0).range(1..=nc));
                        ui.label("bis");
                        ui.add(super::num(&mut e.cols.1).range(e.cols.0..=nc));
                    });
                });
                ui.end_row();
            });
            if e.opts.delim == b',' && e.opts.decimal == b',' {
                ui.label("Komma ist Trennzeichen und Dezimaltrenner zugleich. Zahlen werden deshalb in Anführungszeichen gesetzt.");
            }
            ui.add_space(6.0);
            go = ui.button("Speichern unter …").clicked();
        });
        if go {
            let d = &self.open[i].doc;
            let mut dlg = rfd::FileDialog::new().add_filter("CSV", &["csv", "tsv", "txt"]).set_file_name(&d.name);
            if let Some(dir) = d.path.parent() {
                dlg = dlg.set_directory(dir);
            }
            if let Some(p) = dlg.save_file() {
                let mut o = e.opts.clone();
                o.rows = (!e.all_rows).then(|| e.rows.0 - 1..e.rows.1);
                o.cols = (!e.all_cols).then(|| e.cols.0 - 1..e.cols.1);
                self.start_save(i, p, o);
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
        let mut go = false;
        let files = self.file_items(f.doc);
        window("Berechnete Spalte").open(&mut keep).default_width(620.0).show(ctx, |ui| {
            ui.label("Formel");
            let w = ui.available_width();
            let r = super::complete::formula_edit(ui, FormulaDialog::field(), &mut f.text, w, &self.open[i].doc, true);
            go = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.horizontal(|ui| {
                if ui.button("Spalte einfügen").on_hover_text("Öffnet die Liste der Spalten. Weitertippen filtert sie.").clicked() {
                    f.text.push('[');
                    super::complete::focus_end(ui.ctx(), FormulaDialog::field(), &f.text);
                }
                ui.menu_button("Funktion einfügen", |ui| {
                    if let Some(t) = function_menu(ui) {
                        f.text += &t;
                    }
                });
            });
            ui.label(
                RichText::new("Tippe einen Teil des Spaltennamens, wähle mit ↑ ↓ und übernimm mit Enter. Beispiel: ([Kraft] - B3) * 9,81").weak(),
            );
            ui.add_space(4.0);
            ui.radio_value(&mut f.replace, false, "Als neue Spalte rechts daneben, rechnet bei Änderungen mit");
            ui.radio_value(&mut f.replace, true, format!("„{}“ durch das Ergebnis ersetzen (einmalig)", v.col_name(f.col)));
            if !f.replace {
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.text_edit_singleline(&mut f.name);
                });
            }
            ui.add_space(4.0);
            super::pick_files(ui, "Anlegen in", &files, f.doc, &mut f.files);
            if let Some(e) = &f.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            ui.add_space(6.0);
            go |= ui.button("Berechnen").clicked();
        });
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
            if f.replace && at.is_none() {
                r = Err("Die zu ersetzende Spalte fehlt.".into());
            }
            r.map_err(|e| if places.len() > 1 { format!("{}: {e}", d.name) } else { e })?;
        }
        for (k, at) in &places {
            let d = &mut self.open[*k].doc;
            if !f.replace {
                // Fehlt die Nachbarspalte, kommt die neue ans Ende.
                d.add_formula_col(at.map_or(d.view.n_cols(), |c| c + 1), &f.name, "", &f.text)?;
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
                job: Job::spawn("Spalte berechnen", move |p| calc::column_values(&view, &text, p)),
            });
        }
        Ok(places.len())
    }

    fn filter_dialog(&mut self, ctx: &Context) {
        let Some(mut f) = self.filter.take() else { return };
        let Some(i) = self.pos(f.doc) else { return };
        if f.col >= self.open[i].doc.view.n_cols() {
            return;
        }
        let name = self.open[i].doc.view.col_name(f.col);
        let (mut keep, mut go) = (true, false);
        let files = self.file_items(f.doc);
        window("Spalte filtern").open(&mut keep).default_width(340.0).show(ctx, |ui| {
            ui.label(RichText::new(&name).strong());
            super::chart::steps_ui(ui, &mut f.steps, f.rate);
            if f.steps.iter().any(Step::needs_rate) {
                ui.horizontal(|ui| {
                    let mut auto = f.rate.is_none();
                    if ui.checkbox(&mut auto, "Abtastrate aus der X-Achse des Diagramms").changed() {
                        f.rate = (!auto).then_some(1000.0);
                    }
                    if let Some(r) = &mut f.rate {
                        ui.add(super::num(r).range(1e-9..=1e12).suffix(" Hz"));
                    }
                });
            }
            ui.separator();
            ui.radio_value(&mut f.replace, false, "Als neue Spalte rechts daneben");
            ui.radio_value(&mut f.replace, true, "Spalte ersetzen");
            super::pick_files(ui, "Anwenden in", &files, f.doc, &mut f.files);
            if let Some(e) = &f.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            ui.add_space(4.0);
            go = ui.add_enabled(!f.steps.is_empty() && self.computing.is_empty(), egui::Button::new("Anwenden")).clicked();
            ui.label(RichText::new("Mit sofortiger Vorschau geht das im Diagramm unter „Vorverarbeitung“.").weak());
        });
        if go {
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
                    at: if f.replace { at } else { at + 1 },
                    replace: f.replace,
                    unit: d.view.col_unit(at),
                    name: if f.replace { name.clone() } else { format!("{name} (gefiltert)") },
                    job: Job::spawn("Spalte filtern", move |p| {
                        let mut v = view.axis_values(&axes, p)?;
                        let (mut y, x) = (v.pop()?, v.pop()?);
                        let rate = rate.or_else(|| dsp::sample_rate(&x)).unwrap_or(f64::NAN);
                        Some(dsp::apply(&x, &mut y, &steps, rate).map(|()| y))
                    }),
                });
            }
            if !missing.is_empty() {
                self.fail(format!("„{name}“ fehlt in: {}", missing.join(", ")));
            }
        } else if keep {
            self.filter = Some(f);
        }
    }

    fn import_dialog(&mut self, ctx: &Context) {
        let Some(mut m) = self.import.take() else { return };
        let Some(i) = self.pos(m.doc).filter(|&i| self.open[i].doc.ready()) else { return };
        let mut keep = true;
        let mut done = None;
        let files = self.file_items(m.doc);
        window("Einlesen").open(&mut keep).default_width(800.0).show(ctx, |ui| done = m.ui(ui, &self.open[i].doc, &files));
        let Some(read) = done else {
            if keep {
                self.import = Some(m);
            }
            return;
        };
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

    fn apply_read(&mut self, read: &ReadAs) {
        for o in self.open.iter_mut().filter(|o| read.targets.contains(&o.doc.id)) {
            let f = read.format_for(&o.doc.view.fmt);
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
        window("Info").open(&mut open).show(ctx, |ui| {
            ui.heading("tiny_csv");
            ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
            ui.label("Werkzeug für Messdaten im CSV-Format. MIT-Lizenz.");
            ui.hyperlink_to("Projektseite auf GitHub", env!("CARGO_PKG_REPOSITORY"));
            ui.separator();
            restart = self.updater.ui(ui);
            ui.checkbox(&mut self.settings.auto_update, "Beim Start nach Updates suchen (Anfrage an GitHub)");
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
            Confirm::Quit => (format!("Ungespeicherte Änderungen in: {}", dirty.join(", ")), "Ohne Speichern beenden"),
            Confirm::Restart => (format!("Ungespeicherte Änderungen in: {}", dirty.join(", ")), "Verwerfen und aktualisieren"),
            Confirm::Reparse(..) => {
                ("Mit anderem Trennzeichen wird die Datei neu eingelesen. Deine Änderungen gehen dabei verloren.".into(), "Neu einlesen")
            }
        };
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("frage")).show(ctx, |ui| {
            ui.set_max_width(380.0);
            ui.label(text);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Abbrechen").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    answer = Some(false);
                }
                if ui.button(yes).clicked() {
                    answer = Some(true);
                }
            });
        });
        if let Some(a) = answer {
            let c = self.confirm.take().unwrap();
            if a {
                match c {
                    Confirm::CloseDoc(id) => self.close(id),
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
                    self.open[i].doc.undo();
                }
                if hit(Modifiers::COMMAND, Key::Y) || hit(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) {
                    self.open[i].doc.redo();
                }
            }
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect());
        for p in dropped {
            self.open_path(&p);
        }
    }

    fn welcome(&mut self, ui: &mut Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.25);
            ui.heading("CSV-Datei hierher ziehen");
            ui.add_space(6.0);
            if ui.button("📂 Datei öffnen").clicked() {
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
                "heatmap" | "heatmap-zeit" => Mode::Heatmap,
                "3d" | "3d-zeit" => Mode::Solid,
                _ => Mode::Chart,
            };
            match mode.as_str() {
                "export" => self.open_export(),
                "info" => self.about = true,
                "dunkel" => ctx.set_theme(egui::Theme::Dark),
                "format" => self.open_import(None),
                "formel-alle" => {
                    self.mode = Mode::Table;
                    let mut f = FormulaDialog::new(&self.open[0].doc, 1, self.open.iter().map(|o| o.doc.id).collect());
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
                _ => {}
            }
            if self.mode == Mode::Chart {
                let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
                for d in &docs {
                    self.chart.join(&docs, self.active, d.id);
                }
                self.chart.toggle(&docs, self.active, 1);
                if matches!(mode.as_str(), "getrennt" | "spalten") {
                    self.chart.toggle(&docs, self.active, 3);
                }
                self.chart.demo(&mode);
                self.chart.form = match mode.as_str() {
                    "punkte" => super::chart::Form::Scatter,
                    "balken" => super::chart::Form::Bar,
                    "histogramm" => super::chart::Form::Histogram,
                    "spektrum" => super::chart::Form::Spectrum,
                    _ => super::chart::Form::Line,
                };
            }
        }
        if frames == 2 && mode == "zeitformat" {
            self.open_import(Some(0));
        }
        if frames == 2 && mode == "formel" {
            self.formula = Some(FormulaDialog::new(&self.open[0].doc, 1, self.open.iter().map(|o| o.doc.id).collect()));
        }
        if let (20, "formel", Some(f)) = (frames, mode.as_str(), &mut self.formula) {
            f.text = "2 * [kraft".into();
            super::complete::focus_end(ctx, FormulaDialog::field(), &f.text);
        }
        self.open.iter_mut().filter_map(|o| o.surface.as_mut()).for_each(|s| s.demo());
        if mode.ends_with("-zeit") && frames == 30 {
            for o in &mut self.open {
                if let (Some(s), Some(t)) = (&mut o.surface, o.doc.view.date_clock()) {
                    (s.spec.x, s.spec.y) = (t, Axis::Row);
                }
            }
        }
        let busy = self.chart.busy() || self.open.iter().any(|o| o.surface.as_ref().is_some_and(|s| s.progress().is_some()));
        if frames >= 90 && !busy && frames % 60 == 30 {
            self.request_image(ctx);
        }
    }
}

impl FormulaDialog {
    fn field() -> egui::Id {
        egui::Id::unique("spaltenformel")
    }

    fn new(d: &Document, col: usize, files: Vec<u64>) -> Self {
        let names = Names::new(&d.view);
        let name = names.keys.get(col).cloned().unwrap_or_default();
        Self {
            doc: d.id,
            col,
            text: format!("[{name}]"),
            name: format!("{name} neu"),
            replace: false,
            files: files.into_iter().collect(),
            error: None,
        }
    }
}

impl FilterDialog {
    fn new(doc: u64, col: usize, files: Vec<u64>) -> Self {
        Self { doc, col, steps: vec![], rate: None, replace: false, files: files.into_iter().collect(), error: None }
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

fn window(title: &str) -> egui::Window<'_> {
    egui::Window::new(title).collapsible(false).resizable(false).pivot(egui::Align2::CENTER_CENTER).default_pos(egui::pos2(640.0, 360.0))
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

        egui::Panel::top("werkzeuge").show(root, |ui| {
            ui.add_space(3.0);
            self.toolbar(ui);
            if !self.open.is_empty() {
                self.tabs(ui);
            }
            if self.find.open {
                self.find_bar(ui);
            }
            ui.add_space(2.0);
        });
        egui::Panel::bottom("status").show(root, |ui| {
            ui.add_space(2.0);
            self.status(ui);
            ui.add_space(2.0);
        });
        let dark = root.visuals().dark_mode;
        if !self.open.is_empty() && self.mode == Mode::Chart {
            egui::Panel::left("spalten").default_size(210.0).min_size(150.0).show(root, |ui| self.column_panel(ui));
            let req = egui::Panel::right("kurven").default_size(270.0).min_size(220.0).show(root, |ui| {
                let Self { chart, open, .. } = self;
                chart.side_panel(ui, &open.iter().map(|o| &o.doc).collect::<Vec<_>>(), dark)
            });
            if let Some(Request::AddColumn { doc, name, unit, vals }) = req.inner {
                if let Some(i) = self.pos(doc) {
                    let d = &mut self.open[i].doc;
                    let n = d.view.n_cols();
                    d.put_column(n, false, &name, &unit, Some(&vals));
                    self.say(format!("Spalte „{name}“ am Tabellenende angefügt. Speichern nicht vergessen."));
                }
            }
        }
        if let (Some(i), true) = (self.pos(self.active), matches!(self.mode, Mode::Heatmap | Mode::Solid)) {
            let o = &mut self.open[i];
            let three_d = self.mode == Mode::Solid;
            if o.doc.ready() {
                let s = o.surface.get_or_insert_with(|| Surface::new(&o.doc));
                egui::Panel::right("raster")
                    .default_size(260.0)
                    .min_size(230.0)
                    .show(root, |ui| s.side_panel(ui, &o.doc, three_d, o.table.selection()));
            }
        }
        let bg = if dark { Color32::from_gray(25) } else { Color32::WHITE };
        let margin = if self.mode == Mode::Table && !self.open.is_empty() { 0 } else { 6 };
        let central = egui::CentralPanel::default().frame(egui::Frame::new().fill(bg).inner_margin(margin));
        central.show(root, |ui| {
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
                    ui.horizontal_wrapped(|ui| {
                        let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
                        self.chart.toolbar(ui, &docs, &mut self.split);
                    });
                    if self.split {
                        egui::Panel::bottom("tabelle_unten").resizable(true).default_size(220.0).min_size(100.0).show(ui, |ui| self.table_ui(ui));
                    }
                    let Self { chart, open, .. } = self;
                    chart.show(ui, &open.iter().map(|o| &o.doc).collect::<Vec<_>>(), dark);
                }
                Mode::Heatmap | Mode::Solid => {
                    let o = &mut self.open[i];
                    let Some(s) = &mut o.surface else {
                        ui.centered_and_justified(|ui| ui.add(egui::Spinner::new().size(28.0)));
                        return;
                    };
                    if self.mode == Mode::Heatmap {
                        s.heatmap(ui, &o.doc, self.budget);
                    } else if let Some(rs) = frame.wgpu_render_state() {
                        s.solid(ui, &o.doc, rs, &mut self.gpu, self.budget);
                    }
                }
            }
        });
        self.dialogs(&ctx);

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
            eframe::set_value(storage, "einstellungen", &self.settings);
        }
    }
}
