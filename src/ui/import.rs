//! Einlesemenü: Trennzeichen, Kopf- und Datenzeile, Datums- und Zeitformate mit Vorschau.

use crate::core::calc::{Names, letters, parse_range};
use crate::core::detect::{DELIMS, Format, Kind};
use crate::core::doc::Document;
use crate::core::parse::civil_from_days;
use crate::core::timefmt::Pattern;
use crate::core::view::{ColSrc, ColType, Invalid, View};
use eframe::egui::{self, Align2, Color32, FontId, RichText, Sense, Ui, pos2, vec2};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

/// Gemerkte Einstellungen für Dateien mit gleichem Aufbau.
#[derive(Clone, Serialize, Deserialize)]
pub struct Profile {
    /// Automatisch erkannte Einstellungen, von denen `fmt` abweicht
    base: Format,
    fmt: Format,
    types: Vec<(String, Kind, Option<String>)>,
    #[serde(default)]
    units: Vec<(String, String)>,
    #[serde(default)]
    invalid: Vec<(Invalid, Vec<String>)>,
}

/// Was auf eine oder mehrere Dateien angewendet wird.
#[derive(Clone)]
pub struct ReadAs {
    pub targets: Vec<u64>,
    base: Format,
    fmt: Format,
    pub types: Vec<(String, ColType)>,
    /// Spaltenname und Einheit
    pub units: Vec<(String, String)>,
    /// Regeln für ungültige Werte und die Namen ihrer Spalten
    pub invalid: Vec<(Invalid, Vec<String>)>,
}

impl ReadAs {
    /// Nur was der Benutzer geändert hat, überschreibt die Werte der jeweiligen Datei.
    pub fn format_for(&self, cur: &Format) -> Format {
        let (b, n) = (&self.base, &self.fmt);
        let mut f = cur.clone();
        macro_rules! pick {
            ($($x:ident),*) => { $(if n.$x != b.$x { f.$x = n.$x.clone(); })* };
        }
        pick!(enc, delim, decimal, quoted_newlines, header_row, unit_row, data_start);
        f.header_row = f.header_row.filter(|&h| h < f.data_start);
        f.unit_row = f.unit_row.filter(|&u| u < f.data_start);
        f
    }

    pub fn reparses(&self, cur: &Format) -> bool {
        let f = self.format_for(cur);
        f.delim != cur.delim || f.quoted_newlines != cur.quoted_newlines
    }

    pub fn profile(&self, detected: &Format) -> Profile {
        let types = self.types.iter().map(|(n, t)| (n.clone(), t.kind, t.pattern.as_ref().map(|p| p.text.clone()))).collect();
        Profile { base: detected.clone(), fmt: self.fmt.clone(), types, units: self.units.clone(), invalid: self.invalid.clone() }
    }
}

#[cfg(test)]
impl ReadAs {
    /// Nur andere Einheiten, wie nach dem Fenster „Einlesen“
    pub fn units_only(targets: Vec<u64>, fmt: &Format, units: Vec<(String, String)>) -> Self {
        ReadAs { targets, base: fmt.clone(), fmt: fmt.clone(), types: vec![], units, invalid: vec![] }
    }
}

impl Profile {
    pub fn read_as(&self, doc: u64) -> ReadAs {
        let types = self.types.iter().map(|(n, k, p)| {
            let pattern = p.as_ref().and_then(|p| Pattern::new(p).ok()).map(Arc::new);
            (n.clone(), ColType { kind: *k, pattern })
        });
        let (units, invalid) = (self.units.clone(), self.invalid.clone());
        ReadAs { targets: vec![doc], base: self.base.clone(), fmt: self.fmt.clone(), types: types.collect(), units, invalid }
    }
}

/// Erkennungsmerkmal des Aufbaus: Spaltennamen und Trennzeichen, wie automatisch erkannt.
pub fn signature(d: &Document) -> String {
    let names = Names::new(&d.view).keys.join("\u{1f}");
    let bytes = names.bytes().chain([d.view.fmt.delim]);
    let hash = bytes.fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    format!("{hash:016x}")
}

#[derive(Clone, Copy, PartialEq)]
enum Click {
    Header,
    Unit,
    Data,
}

#[derive(Clone, Default)]
struct TypeEdit {
    kind: Option<Kind>,
    pattern: String,
}

#[derive(Clone, Default)]
struct UnitEdit {
    /// Spalten wie in Excel, z. B. `E:Z`
    range: String,
    unit: String,
}

/// Eine Regel für ungültige Werte, wie sie in den Feldern steht
#[derive(Clone, Default)]
struct InvalidEdit {
    /// Spalten wie in Excel; leer heißt alle
    range: String,
    codes: String,
    min: String,
    max: String,
    replace: bool,
    fill: String,
}

impl InvalidEdit {
    fn new(range: String, r: &Invalid) -> Self {
        let show = |v: f64| super::fmt_num(v, 0..=9);
        let opt = |v: Option<f64>| v.map_or_else(String::new, show);
        let codes: Vec<String> = r.codes.iter().map(|c| show(*c)).collect();
        Self { range, codes: codes.join("; "), min: opt(r.min), max: opt(r.max), replace: r.fill.is_some(), fill: opt(r.fill) }
    }

    /// Spalten und Regel, begrenzt auf die vorhandenen Spalten
    fn read(&self, n: usize) -> Result<(std::ops::Range<usize>, Invalid), String> {
        let cols = if self.range.trim().is_empty() { 0..n } else { Import::cols(&self.range, n)? };
        let num = |t: &str| super::parse_num(t).ok_or_else(|| format!("„{}“ ist keine Zahl.", t.trim()));
        let opt = |t: &str| if t.trim().is_empty() { Ok(None) } else { num(t).map(Some) };
        let codes = self.codes.split(';').filter(|t| !t.trim().is_empty()).map(num).collect::<Result<_, _>>()?;
        let (min, max) = (opt(&self.min)?, opt(&self.max)?);
        if min.zip(max).is_some_and(|(a, b)| a > b) {
            return Err("Die untere Grenze liegt über der oberen.".into());
        }
        let fill = if self.replace { Some(num(&self.fill).map_err(|_| "Bitte den Ersatzwert angeben.")?) } else { None };
        Ok((cols, Invalid { codes, min, max, fill }))
    }
}

/// Spaltenbereich wie in Excel: `E`, `E:Z` oder `E2:Z20`
pub fn col_text(c: &std::ops::Range<usize>) -> String {
    if c.len() == 1 { letters(c.start) } else { format!("{}:{}", letters(c.start), letters(c.end - 1)) }
}

pub struct Import {
    pub doc: u64,
    base: Format,
    fmt: Format,
    types: BTreeMap<usize, TypeEdit>,
    click: Click,
    /// Dateien, auf die angewendet wird
    files: HashSet<u64>,
    /// Spalte, deren Zeitformat gerade zusammengestellt wird
    edit: Option<usize>,
    pub remember: bool,
    /// Vorschau, falls die Datei anders zerlegt wird als derzeit geöffnet
    probe: Option<View>,
    scroll: bool,
    units: Vec<UnitEdit>,
    invalid: Vec<InvalidEdit>,
    /// Die Suche nach Ersatzwerten blieb ohne Treffer
    none_found: bool,
    /// „Abbrechen“ wurde gedrückt
    pub cancel: bool,
}

const PRESETS: &[(&str, &[&str])] = &[
    (
        "Datum",
        &[
            "TT.MM.JJJJ",
            "TT.MM.JJ",
            "JJJJ-MM-TT",
            "JJJJ_MM_TT",
            "JJJJ/MM/TT",
            "TT/MM/JJJJ",
            "MM/TT/JJJJ",
            "TT_MM_JJJJ",
            "TT-MMM-JJJJ",
            "JJJJMMTT",
            "TTMMJJJJ",
            "JJMMTT",
            "TTMMJJ",
        ],
    ),
    ("Uhrzeit", &["hh:mm:ss", "hh:mm:ss.fff", "hh:mm:ss:fff", "hh:mm", "hh_mm_ss", "hh-mm-ss", "hhmmss", "hhmmssfff", "h:mm:ss AP"]),
    (
        "Zeitstempel",
        &[
            "TT.MM.JJJJ hh:mm:ss.fff",
            "JJJJ-MM-TT hh:mm:ss.fff",
            "JJJJ-MM-TTThh:mm:ss.fffZ",
            "JJJJ-MM-TTThh:mm:ss.fff*",
            "JJJJ_MM_TT_hh_mm_ss",
            "JJJJMMTT_hhmmss",
            "JJJJMMTTThhmmss",
            "MM/TT/JJJJ h:mm:ss AP",
        ],
    ),
];

fn describe(v: f64, kind: Kind) -> String {
    if !v.is_finite() {
        return "nicht lesbar".into();
    }
    if !kind.is_time() {
        return super::fmt_num(v, 0..=6);
    }
    let day = (v / 86400.0).floor();
    let ms = ((v - day * 86400.0) * 1000.0).round() as u64;
    let clock = format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    let (y, m, d) = civil_from_days(day as i64);
    match kind {
        Kind::Clock => clock,
        Kind::Date => format!("{d:02}.{m:02}.{y}"),
        _ => format!("{d:02}.{m:02}.{y} {clock}"),
    }
}

impl Import {
    pub fn new(d: &Document, column: Option<usize>, files: &[u64], remember: bool) -> Self {
        let mut types = BTreeMap::new();
        for c in 0..d.view.n_cols() {
            if let Some(t) = d.view.types.get(&d.view.col_src(c)) {
                let pattern = t.pattern.as_ref().map_or_else(String::new, |p| p.text.clone());
                types.insert(c, TypeEdit { kind: Some(t.kind), pattern });
            }
        }
        if let Some(c) = column {
            types
                .entry(c)
                .or_insert_with(|| TypeEdit { kind: Some(d.view.kind(c)).filter(|k| k.is_time()).or(Some(Kind::Time)), ..Default::default() });
        }
        // Benachbarte Spalten mit gleicher Einheit stehen in einer Zeile.
        let mut units: Vec<UnitEdit> = vec![];
        let mut start = 0;
        let unit = |c: usize| d.view.units.get(&d.view.col_src(c));
        for c in 1..=d.view.n_cols() {
            if c == d.view.n_cols() || unit(c) != unit(start) {
                if let Some(u) = unit(start) {
                    units.push(UnitEdit { range: col_text(&(start..c)), unit: u.clone() });
                }
                start = c;
            }
        }
        // Jede Regel steht einmal je zusammenhängendem Bereich; gilt sie überall, bleibt der Bereich leer.
        let mut invalid = vec![];
        let orig = (0..d.view.n_cols()).filter(|&c| matches!(d.view.col_src(c), ColSrc::Orig(_))).count();
        for (r, list) in d.view.invalid.list() {
            if list.len() >= orig {
                invalid.push(InvalidEdit::new(String::new(), &r));
                continue;
            }
            let mut cols: Vec<usize> = list.into_iter().filter_map(|c| d.view.col_pos(c)).collect();
            cols.sort_unstable();
            for run in cols.chunk_by(|a, b| a + 1 == *b) {
                invalid.push(InvalidEdit::new(col_text(&(run[0]..run[run.len() - 1] + 1)), &r));
            }
        }
        let fmt = d.view.fmt.clone();
        Self {
            doc: d.id,
            base: fmt.clone(),
            fmt,
            types,
            click: Click::Header,
            files: files.iter().copied().collect(),
            edit: column,
            remember,
            probe: None,
            scroll: column.is_some(),
            units,
            invalid,
            none_found: false,
            cancel: false,
        }
    }

    /// Legt eine Zeile für die Einheit dieser Spalten an.
    pub fn add_unit(&mut self, cols: std::ops::Range<usize>) {
        let range = col_text(&cols);
        if !self.units.iter().any(|u| u.range == range) {
            self.units.push(UnitEdit { range, unit: String::new() });
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn add_invalid(&mut self, r: Invalid) {
        self.invalid.push(InvalidEdit::new(String::new(), &r));
    }
    #[cfg(test)]
    pub fn set_invalid(&mut self, range: &str, codes: &str, max: &str, fill: &str) {
        let t = |s: &str| s.to_owned();
        let e = InvalidEdit { range: t(range), codes: t(codes), max: t(max), replace: !fill.is_empty(), fill: t(fill), ..Default::default() };
        self.invalid.push(e);
    }
    #[cfg(test)]
    pub fn invalid_list(&self) -> Vec<[String; 4]> {
        self.invalid.iter().map(|e| [&e.range, &e.codes, &e.max, &e.fill].map(Clone::clone)).collect()
    }

    #[cfg(test)]
    pub fn set_unit(&mut self, range: &str, unit: &str) {
        self.units.push(UnitEdit { range: range.into(), unit: unit.into() });
    }
    #[cfg(test)]
    pub fn unit_list(&self) -> Vec<(String, String)> {
        self.units.iter().map(|u| (u.range.clone(), u.unit.clone())).collect()
    }

    fn unit_cols(e: &UnitEdit, n: usize) -> Result<std::ops::Range<usize>, String> {
        Self::cols(&e.range, n)
    }

    /// Spalten eines Bereichs, begrenzt auf die vorhandenen
    fn cols(range: &str, n: usize) -> Result<std::ops::Range<usize>, String> {
        let (cols, ..) = parse_range(range).ok_or("Bitte wie E, E:Z oder E2:Z20 angeben.")?;
        if cols.start >= n {
            return Err(format!("Spalte {} gibt es nicht.", letters(cols.start)));
        }
        Ok(cols.start..cols.end.min(n))
    }

    fn units_ui(&mut self, ui: &mut Ui, v: &View) {
        use super::kit;
        let n = v.n_cols();
        kit::row(ui, |ui| {
            ui.label(RichText::new("Einheiten").font(kit::bold(13.0)));
            if ui.button("Einheit hinzufügen").on_hover_text("Legt die Einheit für eine oder viele Spalten fest").clicked() {
                self.units.push(UnitEdit::default());
            }
        });
        let mut gone = None;
        for (i, u) in self.units.iter_mut().enumerate() {
            kit::row(ui, |ui| {
                ui.label("Spalten");
                ui.add(egui::TextEdit::singleline(&mut u.range).desired_width(110.0).hint_text("z. B. E:Z"));
                ui.label("haben die Einheit");
                ui.add(egui::TextEdit::singleline(&mut u.unit).desired_width(80.0).hint_text("z. B. mm"));
                if ui.button("✕").on_hover_text("Diese Angabe entfernen").clicked() {
                    gone = Some(i);
                }
                match Self::unit_cols(u, n) {
                    Ok(c) if c.len() == 1 => ui.label(v.col_name(c.start)),
                    Ok(c) => {
                        let count = super::app::thousands(c.len() as u64);
                        ui.label(format!("{count} Spalten: {} bis {}", v.col_name(c.start), v.col_name(c.end - 1)))
                    }
                    Err(_) if u.range.trim().is_empty() => ui.label(""),
                    Err(e) => ui.colored_label(ui.visuals().error_fg_color, e),
                };
            });
        }
        if let Some(i) = gone {
            self.units.remove(i);
        }
        let text = "Eine Einheit gilt immer für ganze Spalten, auch bei Angaben wie A1:Z20. Überschneiden sich Angaben, zählt die untere. \
                    Ohne Angabe gilt die Einheitenzeile der Datei. Die Datei selbst wird nicht verändert.";
        kit::note(ui, text);
    }

    /// Sucht an mehreren Stellen der Datei nach weit abseits liegenden, exakt wiederholten Werten.
    fn find_codes(v: &View) -> Vec<f64> {
        const ROWS: u64 = 500;
        let mut v = v.clone();
        v.invalid = Arc::default();
        let (first, n) = (v.fmt.data_start, v.n_rows());
        let last = n.saturating_sub(ROWS).max(first);
        let mut starts: Vec<u64> = (0..8).map(|i| first + (last - first) * i / 7).collect();
        starts.dedup();
        let cols = v.n_cols();
        let step = cols.div_ceil(200).max(1);
        let mut codes: Vec<f64> = vec![];
        for c in (0..cols).step_by(step).filter(|&c| v.kind(c) == Kind::Number) {
            let vals: Vec<f32> = starts.iter().flat_map(|&s| v.cell_values(s.min(n)..(s + ROWS).min(n), c..c + 1)).map(|x| x as f32).collect();
            if let Some((code, _)) = crate::core::grid::find_dropouts(&vals) {
                let code = code as f64;
                if !codes.contains(&code) {
                    codes.push(code);
                }
            }
        }
        codes.truncate(5);
        codes
    }

    /// Trägt gefundene Ersatzwerte in die Regel für alle Spalten ein.
    pub fn suggest(&mut self, v: &View) {
        let codes = Self::find_codes(v);
        self.none_found = codes.is_empty();
        if !codes.is_empty() {
            let found = InvalidEdit::new(String::new(), &Invalid { codes, ..Default::default() });
            match self.invalid.iter_mut().find(|e| e.range.trim().is_empty()) {
                Some(e) => e.codes = found.codes,
                None => self.invalid.insert(0, found),
            }
        }
    }

    fn invalid_ui(&mut self, ui: &mut Ui, v: &View) {
        use super::kit;
        let n = v.n_cols();
        kit::row(ui, |ui| {
            ui.label(RichText::new("Ungültige Werte").font(kit::bold(13.0)));
            if ui.button("Regel hinzufügen").on_hover_text("Legt fest, welche Zahlen nicht als Messwert zählen").clicked() {
                self.invalid.push(InvalidEdit::default());
                self.none_found = false;
            }
            let hint = "Sucht in Stichproben nach Werten wie −999, die weit abseits liegen und sich exakt wiederholen";
            if ui.button("Ersatzwerte suchen").on_hover_text(hint).clicked() {
                self.suggest(v);
            }
            if self.none_found {
                ui.label(RichText::new("Nichts Auffälliges gefunden.").weak());
            }
        });
        let mut gone = None;
        for (i, e) in self.invalid.iter_mut().enumerate() {
            let state = e.read(n);
            kit::row(ui, |ui| {
                let field = |ui: &mut Ui, t: &mut String, w: f32, hint: &str| {
                    ui.add(egui::TextEdit::singleline(t).desired_width(w).hint_text(hint));
                };
                ui.label("Spalten");
                field(ui, &mut e.range, 64.0, "alle");
                ui.label("ungültig:");
                field(ui, &mut e.codes, 110.0, "z. B. -999; 9999");
                ui.label("unter");
                field(ui, &mut e.min, 64.0, "offen");
                ui.label("über");
                field(ui, &mut e.max, 64.0, "offen");
                ui.label("→");
                ui.allocate_ui(vec2(108.0, kit::ROW), |ui| {
                    kit::combo(ui, ("ersatz", i), if e.replace { "Fester Wert" } else { "Lücke" }, |ui| {
                        ui.selectable_value(&mut e.replace, false, "Lücke");
                        ui.selectable_value(&mut e.replace, true, "Fester Wert");
                    });
                });
                if e.replace {
                    field(ui, &mut e.fill, 56.0, "z. B. 0");
                }
                if ui.button("✕").on_hover_text("Diese Regel entfernen").clicked() {
                    gone = Some(i);
                }
            });
            if let Err(t) = state {
                ui.colored_label(ui.visuals().error_fg_color, t);
            }
        }
        if let Some(i) = gone {
            self.invalid.remove(i);
        }
        let text = "Leere Felder und Text sind immer ungültig. Regeln gelten überall außer für Datum und Uhrzeit; bei mehreren zählt die untere. \
                    Grenzen besser nur für Messspalten angeben (z. B. E:Z), denn „alle“ trifft auch Achsen wie Zeit oder Weg. \
                    Ein fester Wert zählt in Kennwerten mit. Die Datei bleibt unverändert, ungültige Zahlen stehen in der Tabelle grau.";
        kit::note(ui, text);
    }

    fn col_type(e: &TypeEdit) -> Result<Option<ColType>, String> {
        if e.pattern.trim().is_empty() {
            return Ok(e.kind.map(Into::into));
        }
        let p = Pattern::new(&e.pattern)?;
        // Datum oder Uhrzeit allein lässt sich auch aus einem vollen Zeitstempel nehmen.
        let kind = match (e.kind, p.kind) {
            (Some(k @ (Kind::Date | Kind::Clock)), Kind::Time) => k,
            (_, k) => k,
        };
        Ok(Some(ColType { kind, pattern: Some(Arc::new(p)) }))
    }

    fn preview(&mut self, d: &Document) -> View {
        let same = |f: &Format| f.delim == self.fmt.delim && f.quoted_newlines == self.fmt.quoted_newlines;
        let mut v = if same(&d.view.fmt) {
            d.view.clone()
        } else {
            if self.probe.as_ref().is_none_or(|p| !same(&p.fmt)) {
                self.probe = Some(View::probe(&d.view, &self.fmt));
            }
            self.probe.clone().unwrap()
        };
        v.fmt = self.fmt.clone();
        let types = self.types.iter().filter_map(|(c, e)| Some((v.col_src(*c), Self::col_type(e).ok()??))).collect();
        v.types = Arc::new(types);
        v
    }

    /// Liefert die Einstellungen, sobald „Anwenden“ gedrückt wurde. `files`: alle offenen Dateien.
    pub fn ui(&mut self, ui: &mut Ui, d: &Document, files: &[super::FileItem]) -> Option<ReadAs> {
        let v = self.preview(d);
        // Feste Höhe, sonst zieht der Trennstrich das Fenster auf.
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 262.0), egui::Layout::left_to_right(egui::Align::Min), |ui| {
            ui.vertical(|ui| {
                ui.set_max_width(330.0);
                self.general(ui, d);
            });
            ui.separator();
            self.rows(ui, &v);
        });
        ui.separator();
        // Nur der mittlere Teil rollt, damit „Anwenden“ auch in niedrigen Fenstern sichtbar bleibt.
        let h = (ui.ctx().content_rect().height() - 430.0).max(120.0);
        egui::ScrollArea::vertical().id_salt("mitte").max_height(h).auto_shrink([false, true]).show(ui, |ui| {
            self.columns(ui, &v);
            ui.separator();
            self.invalid_ui(ui, &v);
            ui.separator();
            self.units_ui(ui, &v);
            ui.separator();
            super::pick_files(ui, "Gilt für", files, self.doc, &mut self.files);
        });
        ui.separator();
        let n = v.n_cols();
        let bad = self.types.values().any(|e| Self::col_type(e).is_err())
            || self.units.iter().any(|u| !u.range.trim().is_empty() && Self::unit_cols(u, n).is_err())
            || self.invalid.iter().any(|e| e.read(n).is_err());
        let mut go = false;
        super::kit::row(ui, |ui| {
            let hint = "Dateien mit demselben Kopf öffnen sich künftig gleich mit diesen Angaben. Ausschalten löscht gemerkte Angaben.";
            super::kit::check(ui, &mut self.remember, "Für Dateien mit diesem Aufbau merken und beim Öffnen anwenden", hint);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match super::kit::confirm(ui, "Anwenden", !bad) {
                Some(true) => go = true,
                Some(false) => self.cancel = true,
                None => {}
            });
        });
        if !go {
            return None;
        }
        let mut r = self.read_as(d);
        r.targets = self.files.iter().copied().collect();
        Some(r)
    }

    pub fn read_as(&mut self, d: &Document) -> ReadAs {
        let names = Names::new(&self.preview(d));
        let types = self.types.iter().filter_map(|(c, e)| Some((names.keys.get(*c)?.clone(), Self::col_type(e).ok()??))).collect();
        let mut units = BTreeMap::new();
        for u in &self.units {
            if let Ok(cols) = Self::unit_cols(u, names.keys.len()) {
                let unit = u.unit.trim().trim_matches(|c| "[]".contains(c));
                units.extend(cols.map(|c| (c, unit.to_owned())));
            }
        }
        let units = units.into_iter().map(|(c, u)| (names.keys[c].clone(), u)).collect();
        let rule = |e: &InvalidEdit| e.read(names.keys.len()).ok().map(|(c, r)| (r, names.keys[c].to_vec()));
        let invalid = self.invalid.iter().filter_map(rule).filter(|r| !r.0.is_empty()).collect();
        ReadAs { targets: vec![self.doc], base: self.base.clone(), fmt: self.fmt.clone(), types, units, invalid }
    }

    fn general(&mut self, ui: &mut Ui, d: &Document) {
        use super::kit;
        const W: f32 = 112.0;
        let f = &mut self.fmt;
        kit::prop_w(ui, W, "Trennzeichen", "", |ui| {
            ui.allocate_ui(vec2(ui.available_width() - 60.0, kit::ROW - 2.0), |ui| super::app::delim_combo(ui, "fd", &mut f.delim));
            let own = !DELIMS.contains(&f.delim);
            let mut t = if own { (f.delim as char).to_string() } else { String::new() };
            let r = kit::wide(ui, egui::TextEdit::singleline(&mut t).hint_text("eig."));
            if r.on_hover_text("Eigenes Trennzeichen").changed() {
                if let Some(c) = t.chars().last().filter(|c| c.is_ascii() && !c.is_ascii_alphanumeric() && !"\"\r\n".contains(*c)) {
                    f.delim = c as u8;
                }
            }
        });
        kit::prop_w(ui, W, "Dezimaltrenner", "", |ui| super::app::decimal_combo(ui, "fz", &mut f.decimal));
        kit::prop_w(ui, W, "Kodierung", "", |ui| super::app::enc_combo(ui, "fk", &mut f.enc));
        let hints = ["Die Datei hat eine Zeile mit Spaltennamen. Ausgeschaltet heißen die Spalten „Spalte 1“, „Spalte 2“ …", "Die Datei hat eine eigene Zeile mit Einheiten wie „mm“ oder „N“."];
        for ((label, r), hint) in [("Kopfzeile", &mut f.header_row), ("Einheitenzeile", &mut f.unit_row)].into_iter().zip(hints) {
            kit::prop_w(ui, W, label, "", |ui| {
                let mut on = r.is_some();
                if kit::check(ui, &mut on, "", hint).changed() {
                    *r = on.then_some(0);
                }
                let mut n = r.map_or(1, |r| r + 1);
                ui.add_enabled_ui(on, |ui| {
                    if kit::wide(ui, super::num(&mut n).range(1..=10_000_000).prefix("Zeile ")).changed() {
                        *r = Some(n - 1);
                    }
                });
            });
        }
        kit::prop_w(ui, W, "Daten ab", "", |ui| {
            let mut n = f.data_start + 1;
            if kit::wide(ui, super::num(&mut n).range(1..=10_000_000).prefix("Zeile ")).changed() {
                f.data_start = n - 1;
            }
        });
        let hint = "Einschalten, wenn Text in Anführungszeichen über mehrere Zeilen geht. Sonst gilt jeder Zeilenumbruch als neue Tabellenzeile.";
        kit::prop_w(ui, W, "Textfelder", "", |ui| kit::check(ui, &mut f.quoted_newlines, "mit Zeilenumbrüchen", hint));
        if f.delim == b',' && f.decimal == b',' {
            ui.colored_label(ui.visuals().warn_fg_color, "Komma ist Trennzeichen und Dezimaltrenner zugleich.");
        }
        if kit::buttons(ui, &[("Automatisch erkennen", "Verwirft die Angaben in diesem Fenster", true)]).is_some() {
            self.fmt = d.detected.clone();
            self.types.clear();
        }
    }

    /// Vorschau der ersten Zeilen; ein Klick legt Kopf- oder Datenzeile fest.
    fn rows(&mut self, ui: &mut Ui, v: &View) {
        ui.vertical(|ui| {
            ui.set_width(ui.available_width());
            let hint = "Ein zweiter Klick auf dieselbe Zeile hebt Kopf- oder Einheitenzeile wieder auf.";
            super::kit::prop_w(ui, 160.0, "Klick auf eine Zeile setzt", hint, |ui| {
                super::kit::choice(
                    ui,
                    &mut self.click,
                    &[(Click::Header, "Kopfzeile", hint), (Click::Unit, "Einheiten", hint), (Click::Data, "Datenbeginn", "")],
                )
            });
            const H: f32 = 18.0;
            const W: f32 = 92.0;
            let n = v.n_rows().min(self.fmt.data_start.max(50) + 50) as usize;
            let cols = v.n_cols().min(30);
            let accent = super::kit::of(ui).accent;
            let (text, weak) = (ui.visuals().text_color(), ui.visuals().weak_text_color());
            egui::ScrollArea::both().id_salt("vorschau").max_height(210.0).auto_shrink(false).show_rows(ui, H, n, |ui, rows| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for r in rows {
                    let row = r as u64;
                    let (rect, resp) = ui.allocate_exact_size(vec2(W * cols as f32 + 100.0, H), Sense::click());
                    let (bg, role) = if Some(row) == self.fmt.header_row {
                        (accent.gamma_multiply(0.3), "Kopf")
                    } else if Some(row) == self.fmt.unit_row {
                        (accent.gamma_multiply(0.18), "Einheit")
                    } else if row == self.fmt.data_start {
                        (accent.gamma_multiply(0.1), "Daten")
                    } else if resp.hovered() {
                        (ui.visuals().faint_bg_color, "")
                    } else {
                        (Color32::TRANSPARENT, "")
                    };
                    let p = ui.painter();
                    p.rect_filled(rect, 0.0, bg);
                    let y = rect.center().y;
                    p.text(pos2(rect.min.x + 4.0, y), Align2::LEFT_CENTER, role, FontId::proportional(11.0), text);
                    p.text(pos2(rect.min.x + 92.0, y), Align2::RIGHT_CENTER, r + 1, FontId::monospace(11.0), weak);
                    for c in 0..cols {
                        let x = rect.min.x + 100.0 + c as f32 * W;
                        let clip = egui::Rect::from_min_max(pos2(x, rect.min.y), pos2(x + W - 6.0, rect.max.y)).intersect(ui.clip_rect());
                        let color = if row < self.fmt.data_start && role.is_empty() { weak } else { text };
                        ui.painter().with_clip_rect(clip).text(pos2(x, y), Align2::LEFT_CENTER, v.cell(row, c), FontId::monospace(11.5), color);
                    }
                    if resp.clicked() {
                        match self.click {
                            // Ein zweiter Klick schaltet die Zeile wieder ab.
                            Click::Header if self.fmt.header_row == Some(row) => self.fmt.header_row = None,
                            Click::Unit if self.fmt.unit_row == Some(row) => self.fmt.unit_row = None,
                            Click::Header => {
                                self.fmt.header_row = Some(row);
                                self.fmt.unit_row = self.fmt.unit_row.filter(|u| *u != row);
                                self.fmt.data_start = self.fmt.data_start.max(row + 1);
                            }
                            Click::Unit => {
                                self.fmt.unit_row = Some(row);
                                self.fmt.header_row = self.fmt.header_row.filter(|h| *h != row);
                                self.fmt.data_start = self.fmt.data_start.max(row + 1);
                            }
                            Click::Data => self.fmt.data_start = row,
                        }
                    }
                }
            });
        });
    }

    fn columns(&mut self, ui: &mut Ui, v: &View) {
        let n = v.n_cols();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Datum und Uhrzeit").font(super::kit::bold(13.0)));
            let b = ui.button("Weitere Spalte …");
            super::kit::panel(&b, "weitere_spalte", |ui| {
                if let Some(c) = super::column_list(ui, "einlesen", v, None, &|c| !self.types.contains_key(&c)) {
                    self.types.insert(c, TypeEdit { kind: Some(Kind::Time), ..Default::default() });
                    ui.close();
                }
            });
        });
        // Zeit- und Textspalten stehen von selbst in der Liste; Text könnte ein unbekanntes Format sein.
        let mut list: Vec<usize> = (0..n.min(60)).filter(|&c| !self.types.contains_key(&c) && v.guess_kind(c) != Kind::Number).take(12).collect();
        list.extend(self.types.keys().copied().filter(|c| *c < n));
        list.sort();
        if list.is_empty() {
            ui.label(RichText::new("Keine Spalte mit Datum oder Uhrzeit erkannt.").weak());
            return;
        }
        let text = "Das Programm erkennt Typ und Format von selbst. Steht ganz rechts der richtige Wert, musst du nichts eintragen. \
                    Sonst wähle eine Vorlage oder beschreibe unter „Selbst festlegen“, wie die Zeit in der Datei geschrieben ist.";
        super::kit::note(ui, text);
        let mut editor = None;
        // Was das Fenster breiter ist als nötig, bekommen die Spaltennamen.
        let wide = (ui.available_width() - 940.0).max(100.0);
        let right = ui.max_rect().right();
        egui::ScrollArea::vertical().id_salt("formate").max_height(150.0).show(ui, |ui| {
            egui::Grid::new("zeitformate").num_columns(4).spacing(vec2(10.0, 5.0)).show(ui, |ui| {
                for t in ["Spalte", "Typ", "Format in der Datei", "In der Datei  →  gelesen als"] {
                    ui.label(RichText::new(t).weak());
                }
                ui.end_row();
                for c in list {
                    let mut e = self.types.get(&c).cloned().unwrap_or_default();
                    let auto = v.guess_kind(c);
                    let name = |k: Kind| Kind::ALL.iter().find(|x| x.0 == k).map_or("", |x| x.1);
                    let mut changed = false;
                    let (cell, r) = ui.allocate_exact_size(vec2(wide, super::kit::ROW - 2.0), Sense::hover());
                    let (full, font) = (v.col_name(c), FontId::proportional(13.0));
                    let short = super::kit::clip(ui, &full, cell.width(), font.clone(), true);
                    ui.painter().text(cell.left_center(), Align2::LEFT_CENTER, short, font, ui.visuals().text_color());
                    let r = r.on_hover_text(full);
                    if std::mem::take(&mut self.scroll) {
                        r.scroll_to_me(None);
                    }
                    let title = e.kind.map_or_else(|| format!("Automatisch ({})", name(auto)), |k| name(k).to_owned());
                    ui.allocate_ui(vec2(170.0, super::kit::ROW - 2.0), |ui| {
                        super::kit::combo(ui, ("typ", c), title, |ui| {
                            changed |= ui.selectable_value(&mut e.kind, None, "Automatisch").changed();
                            for (k, n) in Kind::ALL {
                                changed |= ui.selectable_value(&mut e.kind, Some(k), n).changed();
                            }
                        });
                    });
                    // Zahlen brauchen kein Format; erst der Typ Datum oder Uhrzeit schaltet es frei.
                    let number = Self::col_type(&e).ok().flatten().map_or(e.kind.unwrap_or(auto), |t| t.kind) == Kind::Number;
                    ui.add_enabled_ui(!number, |ui| {
                        ui.horizontal(|ui| {
                            let first = v.cell(self.fmt.data_start, c);
                            let known = !number
                                && v.cell_values(self.fmt.data_start..(self.fmt.data_start + 1).min(v.n_rows()).max(self.fmt.data_start), c..c + 1)
                                    .first()
                                    .is_some_and(|x| x.is_finite());
                            let hint = match (number, known) {
                                (true, _) => "nicht nötig".to_owned(),
                                (_, true) => format!("erkannt: {}", suggest(&first)),
                                _ => "Format eintragen".to_owned(),
                            };
                            let edit =
                                egui::TextEdit::singleline(&mut e.pattern).desired_width(190.0).hint_text(hint).font(egui::TextStyle::Monospace);
                            changed |= ui.add(edit).on_hover_text("Leer lassen, wenn die Erkennung stimmt").changed();
                            let editing = self.edit == Some(c);
                            if ui
                                .selectable_label(editing, "Selbst festlegen")
                                .on_hover_text("Format aus Bausteinen zusammenstellen oder frei eintippen")
                                .clicked()
                            {
                                self.edit = (!editing).then_some(c);
                                if !editing && e.pattern.is_empty() {
                                    e.pattern = suggest(&v.cell(self.fmt.data_start, c));
                                    changed = true;
                                }
                            }
                            ui.menu_button("Vorlagen ⏷", |ui| {
                                if ui.button("automatisch").clicked() {
                                    e.pattern.clear();
                                    changed = true;
                                }
                                for (group, list) in PRESETS {
                                    ui.menu_button(*group, |ui| {
                                        for p in *list {
                                            if ui.button(RichText::new(*p).monospace()).clicked() {
                                                e.pattern = (*p).into();
                                                changed = true;
                                            }
                                        }
                                    });
                                }
                            })
                            .response
                            .on_hover_text("Übliche Formate");
                        })
                    });
                    let t = Self::col_type(&e);
                    match &t {
                        Err(m) => {
                            ui.colored_label(ui.visuals().error_fg_color, m);
                        }
                        Ok(t) => {
                            let start = self.fmt.data_start;
                            let rows = start..(start + 100).min(v.n_rows()).max(start);
                            let sample = v.cell(start, c);
                            let kind = t.as_ref().map_or(auto, |t| t.kind);
                            // Lange Beispiele dürfen das Fenster nicht über den Bildschirm hinaus verbreitern.
                            let show = |ui: &mut Ui, text: String, ink| {
                                let room = (right - ui.cursor().left() - 12.0).max(80.0);
                                let short = super::kit::clip(ui, &text, room, FontId::proportional(13.0), false);
                                ui.colored_label(ink, short).on_hover_text(text);
                            };
                            if kind == Kind::Text {
                                show(ui, format!("{sample}  (Text)"), ui.visuals().weak_text_color());
                            } else {
                                let vals = v.cell_values(rows.clone(), c..c + 1);
                                let bad = rows.zip(&vals).filter(|(r, x)| !x.is_finite() && !v.cell(*r, c).trim().is_empty()).count();
                                let line = format!("{sample}  →  {}", describe(vals.first().copied().unwrap_or(f64::NAN), kind));
                                if bad > 0 {
                                    show(ui, format!("{bad} von {} passen nicht: {line}", vals.len()), ui.visuals().warn_fg_color);
                                } else {
                                    show(ui, line, ui.visuals().text_color());
                                }
                            }
                        }
                    }
                    ui.end_row();
                    if self.edit == Some(c) {
                        editor = Some((c, e.clone()));
                    }
                    if changed {
                        // Wer ein Format vorgibt, meint Zeit, auch wenn die Spalte bisher als Zahl galt.
                        if let (false, Ok(Some(t))) = (e.pattern.trim().is_empty(), &Self::col_type(&e)) {
                            e.kind = Some(t.kind);
                        }
                        if e.kind.is_none() && e.pattern.is_empty() {
                            self.types.remove(&c);
                        } else {
                            self.types.insert(c, e);
                        }
                    }
                }
            });
        });
        if let Some((c, e)) = editor {
            self.builder(ui, v, c, e);
        }
    }

    /// Baukasten für ein eigenes Zeitformat.
    fn builder(&mut self, ui: &mut Ui, v: &View, c: usize, mut e: TypeEdit) {
        let sample = v.cell(self.fmt.data_start, c);
        let old = e.pattern.clone();
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(v.col_name(c)).strong());
                ui.label("In der Datei steht:");
                ui.label(RichText::new(&sample).monospace().strong());
            });
            ui.horizontal(|ui| {
                ui.label("Format");
                let t = egui::TextEdit::singleline(&mut e.pattern).desired_width(330.0);
                ui.add(t.hint_text(format!("automatisch, z. B. {}", suggest(&sample))).font(egui::TextStyle::Monospace));
                if ui.button("⌫").on_hover_text("Letztes Zeichen löschen").clicked() {
                    e.pattern.pop();
                }
                if ui.button("Leeren").clicked() {
                    e.pattern.clear();
                }
                if ui.button("Vorschlag").on_hover_text("Aus dem ersten Wert der Spalte ableiten").clicked() {
                    e.pattern = suggest(&sample);
                }
            });
            ui.horizontal_wrapped(|ui| {
                for (t, n) in [
                    ("JJJJ", "Jahr 2026"),
                    ("JJ", "Jahr 26"),
                    ("MM", "Monat"),
                    ("MMM", "Monatsname"),
                    ("TT", "Tag"),
                    ("hh", "Stunde"),
                    ("mm", "Minute"),
                    ("ss", "Sekunde"),
                    ("fff", "Millisekunde"),
                    ("AP", "AM/PM"),
                    ("?", "ein Zeichen"),
                    ("*", "beliebiger Text"),
                ] {
                    if ui.button(format!("{t}  {n}")).clicked() {
                        e.pattern += t;
                    }
                }
                for t in [".", ":", "-", "_", "/", ",", " "] {
                    if ui.button(if t == " " { "Leerzeichen" } else { t }).clicked() {
                        e.pattern += t;
                    }
                }
            });
            let hint = "Großes M steht für Monat, kleines m für Minute. Alle übrigen Zeichen müssen genau so in der Datei stehen.";
            ui.label(RichText::new(hint).weak());
        });
        if e.pattern != old {
            if let (false, Ok(Some(t))) = (e.pattern.trim().is_empty(), &Self::col_type(&e)) {
                e.kind = Some(t.kind);
            }
            self.types.insert(c, e);
        }
    }
}

/// Leitet ein Format aus einem Beispiel ab: erst die üblichen, sonst nach der Folge der Zahlen.
fn suggest(sample: &str) -> String {
    let sample = sample.trim();
    let fits = |p: &str| Pattern::new(p).is_ok_and(|p| p.parse(sample.as_bytes()).is_some());
    if let Some(p) = PRESETS.iter().flat_map(|g| g.1).find(|p| fits(p)) {
        return (*p).into();
    }
    let digits = |t: &str| t.bytes().take_while(u8::is_ascii_digit).count();
    let dated = sample.split(|c: char| !c.is_ascii_digit()).any(|t| t.len() == 4);
    // Beginnt das Datum mit dem Jahr, folgen Monat und Tag. Ohne Jahr ist es eine reine Uhrzeit.
    let date: &[&str] = match (dated, digits(sample) == 4) {
        (false, _) => &[],
        (_, true) => &["JJJJ", "MM", "TT"],
        _ => &["TT", "MM", "JJJJ"],
    };
    let mut parts = date.iter().chain(&["hh", "mm", "ss", "fff"]);
    let (mut out, mut rest) = (String::new(), sample);
    while let Some(c) = rest.chars().next() {
        let letters = rest.find(|c: char| !c.is_alphabetic()).unwrap_or(rest.len());
        let n = if digits(rest) > 0 {
            out += parts.next().unwrap_or(&"*");
            digits(rest)
        } else if letters > 0 {
            // In Anführungszeichen, damit Buchstaben nicht als Baustein gelten.
            out += &format!("'{}'", &rest[..letters]);
            letters
        } else {
            out.push(if c == '\'' { '?' } else { c });
            c.len_utf8()
        };
        rest = &rest[n..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_aus_beispiel() {
        for (s, want) in [
            ("17.08.2026", "TT.MM.JJJJ"),
            ("2026_08_17", "JJJJ_MM_TT"),
            ("11:20:02", "hh:mm:ss"),
            ("2026~08~17 08h55", "JJJJ~MM~TT hh'h'mm"),
            ("17#08#2026 - 08|55|12|345", "TT#MM#JJJJ - hh|mm|ss|fff"),
        ] {
            let p = suggest(s);
            assert_eq!(p, want);
            assert!(Pattern::new(&p).unwrap().parse(s.as_bytes()).is_some(), "{s}");
        }
    }
}
