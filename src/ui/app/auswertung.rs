//! Auswertungsdatei: welche Dateien wie gelesen wurden, welche Spalten berechnet oder gefiltert sind und was das Diagramm
//! zeigt. Beim Öffnen entsteht alles neu aus den Originaldateien; diese selbst bleiben unverändert.

use super::{App, FilterDialog, FormulaDialog, Mode, Place, Redo, Shared};
use crate::core::calc::Names;
use crate::core::doc::Document;
use crate::core::source::Origin;
use crate::core::view::ColSrc;
use crate::ui::chart::ChartState;
use crate::ui::import::{Import, Profile};
use crate::ui::kit;
use eframe::egui::{self, Align, Context, Key, Layout};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};

/// Endung der Auswertungsdateien
pub const EXT: &str = "tinycsv";
const FORMAT: u32 = 1;

/// Wie eine Spalte entstand, sodass sie in einer anderen Sitzung wieder entstehen kann
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Recipe {
    /// Ausgangsspalte
    pub key: String,
    pub what: Redo,
}

/// Eine in dieser Sitzung angelegte Spalte
pub(super) struct Made {
    pub doc: u64,
    pub virt: u32,
    /// Vermerk der Spalte, an dem sie wiederzuerkennen ist
    pub note: String,
    pub recipe: Recipe,
}

#[derive(Serialize, Deserialize)]
struct FileEntry {
    path: PathBuf,
    /// Pfad von der Auswertung aus, falls der Ordner umgezogen ist
    #[serde(default)]
    relative: Option<PathBuf>,
    #[serde(default)]
    origin: Option<Origin>,
    #[serde(default)]
    read: Option<Profile>,
    #[serde(default)]
    columns: Vec<Recipe>,
}

#[derive(Serialize, Deserialize)]
struct SharedEntry {
    key: String,
    files: Vec<usize>,
    what: Redo,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Evaluation {
    program: String,
    format: u32,
    version: String,
    files: Vec<FileEntry>,
    #[serde(default)]
    shared: Vec<SharedEntry>,
    #[serde(default)]
    chart: ChartState,
    #[serde(default)]
    view: String,
    #[serde(default)]
    active: usize,
}

enum Slot {
    Opening(PathBuf, Option<Origin>),
    Open(u64, VecDeque<Recipe>),
    Missing,
}

/// Eine Auswertung, die gerade geöffnet wird
pub(super) struct Restore {
    name: String,
    eval: Evaluation,
    slots: Vec<Slot>,
    /// Dateien, deren X-Achse schon steht
    x_set: HashSet<u64>,
    problems: Vec<String>,
}

/// Rückfrage vor dem Speichern: Was die Auswertung nicht enthalten kann
pub(super) struct SaveCheck {
    problems: Vec<String>,
}

fn mode_name(m: Mode) -> &'static str {
    match m {
        Mode::Table => "Tabelle",
        Mode::Chart => "Diagramm",
        Mode::Heatmap => "Heatmap",
        Mode::Solid => "3D",
    }
}

/// Weg von `base` (einem Ordner) zu `path`, wenn beide auf demselben Laufwerk liegen
fn relative(path: &Path, base: &Path) -> Option<PathBuf> {
    let (p, b): (Vec<Component>, Vec<Component>) = (path.components().collect(), base.components().collect());
    if p.first() != b.first() {
        return None;
    }
    let same = p.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut r = PathBuf::new();
    for _ in same..b.len() {
        r.push("..");
    }
    p[same..].iter().for_each(|c| r.push(c));
    Some(r)
}

pub fn is_evaluation(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXT))
}

impl Restore {
    /// Einleseeinstellungen für eine gerade geöffnete Datei der Auswertung
    pub fn profile(&self, id: u64) -> Option<&Profile> {
        let k = self.slots.iter().position(|s| matches!(s, Slot::Open(d, _) if *d == id))?;
        self.eval.files[k].read.as_ref()
    }

    pub fn owns(&self, id: u64) -> bool {
        self.slots.iter().any(|s| matches!(s, Slot::Open(d, _) if *d == id))
    }
}

impl App {
    /// Spalten, die in dieser Sitzung entstanden und noch so vorhanden sind
    fn live<'a>(&'a self, d: &Document) -> Vec<&'a Made> {
        let v = &d.view;
        self.made
            .iter()
            .filter(|m| m.doc == d.id)
            .filter(|m| {
                let Some(vc) = v.virt.get(m.virt as usize) else { return false };
                let Some(c) = (0..v.n_cols()).find(|&c| v.col_src(c) == ColSrc::Virt(m.virt)) else { return false };
                match &m.recipe.what {
                    Redo::Formula { name, place, .. } if *place != Place::Replace => vc.name == *name && d.column_formula(c).is_some(),
                    _ => vc.note == m.note,
                }
            })
            .collect()
    }

    /// Änderungen, die nur in der Tabelle stecken und sich nicht aus einem Rezept ergeben
    pub(super) fn loose(&self, d: &Document) -> Vec<&'static str> {
        if !d.dirty() {
            return vec![];
        }
        let live = self.live(d);
        let virts: HashSet<u32> = live.iter().map(|m| m.virt).collect();
        let replaced = live.iter().filter(|m| matches!(m.recipe.what, Redo::Formula { place: Place::Replace, .. } | Redo::Filter { place: Place::Replace, .. })).count();
        let v = &d.view;
        let mut out = vec![];
        if !v.edits.is_empty() || v.calcs.iter().any(|c| !matches!(c.target, crate::core::calc::Target::Col(k) if virts.contains(&k))) {
            out.push("geänderte Zellen");
        }
        if v.rows.is_some() {
            out.push("eingefügte oder gelöschte Zeilen");
        }
        if !v.rules.is_empty() {
            out.push("Ersetzungen");
        }
        if let Some(cols) = &v.cols {
            if cols.iter().any(|c| matches!(c, ColSrc::Virt(k) if !virts.contains(k))) {
                out.push("eingefügte oder verknüpfte Spalten");
            }
            let orig: Vec<u32> = cols.iter().filter_map(|c| if let ColSrc::Orig(i) = c { Some(*i) } else { None }).collect();
            if orig.windows(2).any(|w| w[0] >= w[1]) || orig.len() + replaced < v.cols_base {
                out.push("gelöschte oder verschobene Spalten");
            }
        }
        out
    }

    pub(super) fn start_save_evaluation(&mut self) {
        let mut problems = vec![];
        for o in &self.open {
            if o.doc.made() {
                problems.push(format!("{} ist nur im Programm entstanden und fehlt in der Auswertung.", o.doc.name));
                continue;
            }
            let l = self.loose(&o.doc);
            if !l.is_empty() {
                problems.push(format!("{}: {} fehlen, solange die Datei nicht gespeichert ist.", o.doc.name, l.join(", ")));
            }
        }
        if problems.is_empty() {
            self.save_evaluation_as();
        } else {
            self.eval_check = Some(SaveCheck { problems });
        }
    }

    pub(super) fn save_check_dialog(&mut self, ctx: &Context) {
        let Some(c) = &self.eval_check else { return };
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("auswertung_pruefen")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label("Die Auswertung hält fest, wie die Dateien gelesen und bearbeitet wurden. Manches lässt sich so nicht festhalten:");
            ui.add_space(4.0);
            for p in &c.problems {
                ui.label(format!("•  {p}"));
            }
            ui.add_space(4.0);
            kit::note(ui, "Speichere solche Dateien vorher (Strg+S). Die Auswertung verweist dann auf den gespeicherten Stand.");
            ui.add_space(8.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kit::primary(ui, "Trotzdem speichern …", true) {
                    answer = Some(true);
                }
                let no = egui::Button::new("Abbrechen").min_size(egui::vec2(96.0, 26.0));
                if ui.add(no).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    answer = Some(false);
                }
            });
        });
        if let Some(a) = answer {
            self.eval_check = None;
            if a {
                self.save_evaluation_as();
            }
        }
    }

    fn save_evaluation_as(&mut self) {
        let first = self.open.iter().find(|o| !o.doc.made()).map(|o| o.doc.path.clone());
        let name = first.as_ref().and_then(|p| p.file_stem()).map_or("Auswertung".into(), |s| s.to_string_lossy().into_owned());
        let mut dlg = rfd::FileDialog::new().add_filter("Auswertung", &[EXT]).set_file_name(format!("{name}.{EXT}"));
        if let Some(dir) = first.as_ref().and_then(|p| p.parent()) {
            dlg = dlg.set_directory(dir);
        }
        if let Some(p) = dlg.save_file() {
            match self.write_evaluation(&p) {
                Ok(()) => self.say(format!("Auswertung gespeichert: {}", p.display())),
                Err(e) => self.fail(format!("Auswertung konnte nicht gespeichert werden: {e}")),
            }
        }
    }

    /// Beschreibt die offenen Dateien und das Diagramm.
    pub(super) fn evaluation(&self, at: &Path) -> Evaluation {
        let base = at.parent().unwrap_or(Path::new(""));
        let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).filter(|d| !d.made()).collect();
        let index = |id: u64| docs.iter().position(|d| d.id == id);
        let files = docs
            .iter()
            .map(|d| FileEntry {
                path: d.path.clone(),
                relative: relative(&d.path, base),
                origin: d.origin.clone(),
                read: d.ready().then(|| Import::new(d, None, &[], false).read_as(d).profile(&d.detected)),
                columns: self.live(d).into_iter().map(|m| m.recipe.clone()).collect(),
            })
            .collect();
        let shared = self
            .shared
            .iter()
            .map(|s| SharedEntry { key: s.key.clone(), files: s.files.iter().filter_map(|f| index(*f)).collect(), what: s.what.clone() })
            .filter(|s| !s.files.is_empty())
            .collect();
        Evaluation {
            program: "tiny_csv".into(),
            format: FORMAT,
            version: env!("CARGO_PKG_VERSION").into(),
            files,
            shared,
            chart: self.chart.snapshot(&docs),
            view: mode_name(self.mode).into(),
            active: index(self.active).unwrap_or(0),
        }
    }

    pub(super) fn write_evaluation(&self, p: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(&self.evaluation(p)).map_err(|e| e.to_string())?;
        std::fs::write(p, text).map_err(|e| e.to_string())
    }

    /// Liest eine Auswertung. Offene Dateien werden vorher geschlossen.
    pub(super) fn open_evaluation(&mut self, p: &Path) {
        let read = std::fs::read_to_string(p).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str::<Evaluation>(&t).map_err(|e| e.to_string()));
        let eval = match read {
            Ok(e) if e.program == "tiny_csv" && e.format <= FORMAT => e,
            Ok(e) if e.program == "tiny_csv" => {
                return self.fail(format!("Die Auswertung stammt aus einer neueren Version ({}). Bitte aktualisiere tiny_csv.", e.version));
            }
            Ok(_) => return self.fail("Das ist keine Auswertung von tiny_csv."),
            Err(e) => return self.fail(format!("Die Auswertung lässt sich nicht lesen: {e}")),
        };
        self.settings.recent.retain(|r| r != p);
        self.settings.recent.insert(0, p.to_owned());
        self.settings.recent.truncate(12);
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let base = p.parent().unwrap_or(Path::new("")).to_owned();
        self.pending_eval = Some((name, base, eval));
        if !self.open.is_empty() {
            self.request_close_all();
        }
    }

    /// Beginnt mit dem Öffnen, sobald alle Dateien geschlossen sind.
    fn begin_restore(&mut self) {
        if self.restore.is_some() || !self.closing.is_empty() || self.saving.is_some() {
            return;
        }
        if !self.open.is_empty() {
            // Schließen abgebrochen
            if self.confirm.is_none() && self.pending_eval.take().is_some() {
                self.say("Die Auswertung wurde nicht geöffnet.");
            }
            return;
        }
        let Some((name, base, eval)) = self.pending_eval.take() else { return };
        let mut slots = vec![];
        let mut problems = vec![];
        for f in &eval.files {
            let near = f.relative.as_ref().map(|r| base.join(r)).filter(|p| p.exists());
            let Some(path) = Some(f.path.clone()).filter(|p| p.exists()).or(near) else {
                problems.push(format!("{} fehlt", f.path.display()));
                slots.push(Slot::Missing);
                continue;
            };
            let path = std::path::absolute(&path).unwrap_or(path);
            match &f.origin {
                Some(o) => self.open_origin(path.clone(), o.clone()),
                None => self.open_path(&path),
            }
            slots.push(Slot::Opening(path, f.origin.clone()));
        }
        self.restore = Some(Restore { name, eval, slots, x_set: HashSet::new(), problems });
    }

    /// Eine Datei der Auswertung ist da.
    pub(super) fn restore_opened(&mut self, d: &Document) -> bool {
        let Some(r) = &mut self.restore else { return false };
        let at = r.slots.iter().position(|s| matches!(s, Slot::Opening(p, o) if *p == d.path && *o == d.origin));
        let Some(k) = at else { return false };
        r.slots[k] = Slot::Open(d.id, r.eval.files[k].columns.iter().cloned().collect());
        true
    }

    /// Eine Datei der Auswertung ließ sich nicht öffnen.
    pub(super) fn restore_failed(&mut self, p: &Path, why: &str) -> bool {
        let Some(r) = &mut self.restore else { return false };
        let Some(k) = r.slots.iter().position(|s| matches!(s, Slot::Opening(q, _) if q == p)) else { return false };
        r.slots[k] = Slot::Missing;
        r.problems.push(format!("{}: {why}", p.display()));
        true
    }

    /// Führt die Auswertung Schritt für Schritt weiter: erst Spalten, dann das Diagramm.
    pub(super) fn poll_restore(&mut self) {
        if self.pending_eval.is_some() {
            self.begin_restore();
        }
        let Some(mut r) = self.restore.take() else { return };
        let mut waiting = false;
        for k in 0..r.slots.len() {
            let id = match &r.slots[k] {
                Slot::Opening(..) => {
                    waiting = true;
                    continue;
                }
                Slot::Missing => continue,
                Slot::Open(id, _) => *id,
            };
            let Some(i) = self.pos(id) else {
                r.slots[k] = Slot::Missing;
                continue;
            };
            let o = &self.open[i];
            let settled = o.doc.ready()
                && o.signature.is_some()
                && o.types.is_none()
                && o.units.is_none()
                && o.invalid.is_none()
                && o.calc.is_none()
                && !o.doc.calc_pending()
                && !self.computing.iter().any(|c| c.doc == id);
            if !settled {
                waiting = true;
                continue;
            }
            // Gefilterte Spalten brauchen die X-Achse des Diagramms für die Abtastrate.
            if r.x_set.insert(id) {
                let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
                self.chart.preset_x(&docs, id, &r.eval.chart, k);
            }
            let Slot::Open(_, queue) = &mut r.slots[k] else { continue };
            let Some(next) = queue.pop_front() else { continue };
            waiting = true;
            if let Err(e) = self.replay(id, &next) {
                r.problems.push(format!("{}: {e}", self.open[i].doc.name));
            }
        }
        if waiting {
            self.restore = Some(r);
            return;
        }
        self.finish_restore(r);
    }

    fn replay(&mut self, id: u64, r: &Recipe) -> Result<(), String> {
        let i = self.pos(id).ok_or("Datei fehlt")?;
        let col = Names::new(&self.open[i].doc.view).find(&r.key);
        let at_end = self.settings.at_end;
        self.replaying = true;
        let out = match r.what.clone() {
            Redo::Formula { text, name, place } => {
                let f = FormulaDialog { doc: id, col: col.unwrap_or(0), text, name, place, files: HashSet::from([id]), error: None };
                self.add_formula(&f).map(|_| ())
            }
            Redo::Filter { steps, rate, place } => match col {
                Some(col) => {
                    let f = FilterDialog { doc: id, col, steps, rate, place, files: HashSet::from([id]), error: None };
                    self.run_filter(&f);
                    Ok(())
                }
                None => Err(format!("„{}“ fehlt", r.key)),
            },
        };
        self.replaying = false;
        self.settings.at_end = at_end;
        out
    }

    fn finish_restore(&mut self, mut r: Restore) {
        let ids: Vec<Option<u64>> = r.slots.iter().map(|s| if let Slot::Open(id, _) = s { Some(*id) } else { None }).collect();
        let docs: Vec<&Document> = self.open.iter().map(|o| &o.doc).collect();
        let lost = self.chart.apply_state(&docs, &ids, &r.eval.chart);
        r.problems.extend(lost.into_iter().map(|l| format!("{l} fehlt")));
        for s in &r.eval.shared {
            let files: HashSet<u64> = s.files.iter().filter_map(|f| ids.get(*f).copied().flatten()).collect();
            if !files.is_empty() {
                self.shared.push(Shared { key: s.key.clone(), files, what: s.what.clone() });
            }
        }
        self.mode = [Mode::Table, Mode::Chart, Mode::Heatmap, Mode::Solid].into_iter().find(|m| mode_name(*m) == r.eval.view).unwrap_or(Mode::Table);
        if let Some(id) = ids.get(r.eval.active).copied().flatten().or(ids.iter().flatten().next().copied()) {
            self.active = id;
        }
        if r.problems.is_empty() {
            self.say(format!("Auswertung „{}“ geöffnet.", r.name));
        } else {
            self.fail(format!("Auswertung „{}“ geöffnet, aber: {}.", r.name, r.problems.join("; ")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::relative;
    use std::path::Path;

    #[test]
    fn relativer_pfad() {
        let r = |a: &str, b: &str| relative(Path::new(a), Path::new(b)).map(|p| p.to_string_lossy().replace('\\', "/"));
        assert_eq!(r("C:/m/a/x.csv", "C:/m/a").as_deref(), Some("x.csv"));
        assert_eq!(r("C:/m/b/x.csv", "C:/m/a").as_deref(), Some("../b/x.csv"));
        assert_eq!(r("D:/x.csv", "C:/m"), None);
    }
}
