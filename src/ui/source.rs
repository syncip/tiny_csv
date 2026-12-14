//! Fenster für Dateien, die kein einfacher Text sind: Auswahl des Inhalts und Aufbau von Binärdateien

use super::app::thousands;
use super::{colors, kit};
use crate::core::source::binary::{Field, Layout, Stamp, Ty};
use crate::core::source::table::Num;
use crate::core::source::{DELIM, Kind, Origin, Part, arrange, size_text};
use eframe::egui::{self, Context, FontId, RichText, Sense, TextEdit, Ui, pos2, vec2};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// ---- Inhalt auswählen ----------------------------------------------------------------

pub struct Choice {
    pub path: PathBuf,
    kind: Kind,
    parts: Vec<(Part, bool)>,
    filter: String,
    apart: bool,
}

impl Choice {
    pub fn new(path: PathBuf, kind: Kind, parts: Vec<Part>) -> Self {
        // Vorgeschlagen wird, was am ehesten die Messung ist: das erste Blatt oder die längsten Variablen.
        let vars = matches!(kind, Kind::Mat | Kind::Hdf);
        let long = parts.iter().filter(|p| p.problem.is_none()).map(|p| p.rows).max();
        let first = parts.iter().position(|p| p.problem.is_none());
        let on = |i: usize, p: &Part| p.problem.is_none() && if vars { Some(p.rows) == long } else { Some(i) == first };
        let parts = parts.into_iter().enumerate().map(|(i, p)| (p.clone(), on(i, &p))).collect();
        Self { path, kind, parts, filter: String::new(), apart: false }
    }

    fn picked(&self) -> Vec<Part> {
        self.parts.iter().filter(|p| p.1).map(|p| p.0.clone()).collect()
    }

    pub fn origins(&self) -> Vec<Origin> {
        arrange(self.kind, &self.picked(), self.apart)
    }

    /// `Some(true)`: öffnen, `Some(false)`: schließen
    pub fn show(&mut self, ctx: &Context) -> Option<bool> {
        let (mut keep, mut foot) = (true, None);
        let name = self.parts.iter().take(500).map(|p| kit::text_width(ctx, &p.0.name)).fold(0.0, f32::max);
        kit::window(ctx, "Inhalt auswählen", (name + 230.0).clamp(540.0, 960.0)).resizable(true).open(&mut keep).show(ctx, |ui| {
            foot = self.ui(ui);
        });
        if keep { foot } else { Some(false) }
    }

    fn ui(&mut self, ui: &mut Ui) -> Option<bool> {
        let (one, many) = match self.kind {
            Kind::Excel => ("Tabellenblatt", "Tabellenblätter"),
            Kind::Zip => ("Datei", "Dateien"),
            _ => ("Variable", "Variablen"),
        };
        let vars = matches!(self.kind, Kind::Mat | Kind::Hdf);
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        ui.label(format!("{name} enthält mehrere {many}. Welche möchtest du öffnen?"));
        let hit = |p: &Part, f: &str| f.is_empty() || p.name.to_lowercase().contains(f);
        kit::row(ui, |ui| {
            if self.parts.len() > 8 {
                ui.add(TextEdit::singleline(&mut self.filter).hint_text("Suchen …").desired_width(220.0));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let f = self.filter.to_lowercase();
                for (t, v) in [("Keine", false), ("Alle", true)] {
                    if ui.button(t).clicked() {
                        self.parts.iter_mut().filter(|p| p.0.problem.is_none() && hit(&p.0, &f)).for_each(|p| p.1 = v);
                    }
                }
            });
        });
        let f = self.filter.to_lowercase();
        let n = self.parts.iter().filter(|p| hit(&p.0, &f)).count();
        let h = kit::stretch(ui, "inhalt", (self.parts.len() as f32 * 26.0).min(320.0));
        let list = egui::ScrollArea::vertical().max_height(h).min_scrolled_height(h).auto_shrink([false, n == 0]).show(ui, |ui| {
            for (p, on) in self.parts.iter_mut().filter(|p| hit(&p.0, &f)) {
                let r = ui.add_enabled_ui(p.problem.is_none(), |ui| {
                    kit::row(ui, |ui| {
                        let w = ui.available_width();
                        ui.allocate_ui(vec2(w - 180.0, 20.0), |ui| kit::check_row(ui, on, &p.name, p.problem.as_deref().unwrap_or("Angehakt: Dieser Teil der Datei wird geöffnet.")));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let text = p.problem.as_ref().map_or(p.info.as_str(), |e| if e == "Leer" { "leer" } else { "nicht lesbar" });
                            ui.add(egui::Label::new(RichText::new(text).weak()).truncate());
                        });
                    })
                });
                if let Some(e) = &p.problem {
                    r.response.on_hover_text(e).on_disabled_hover_text(e);
                }
            }
        });
        if vars {
            let hint = "Ausgeschaltet stehen Variablen gleicher Länge gemeinsam in einer Tabelle.";
            kit::check(ui, &mut self.apart, "Jede Variable in einen eigenen Reiter", hint);
        }
        let (n, tabs) = (self.picked().len(), self.origins().len());
        if n > 0 {
            let what = if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
            let into = if tabs == 1 { "einem Reiter".to_owned() } else { format!("{tabs} Reitern") };
            let why = if vars && !self.apart { " Gleich lange Variablen kommen in eine Tabelle." } else { "" };
            kit::note(ui, format!("{what} in {into}.{why}"));
        }
        let foot = kit::footer(ui, "Öffnen", n > 0);
        kit::stretched(ui, "inhalt", list.inner_rect.bottom());
        foot
    }
}

// ---- Aufbau einer Binärdatei ---------------------------------------------------------

/// Bytes je Zeile in der Ansicht der Rohdaten
const HEX: usize = 16;
const PREVIEW: usize = 5;
/// So viele Felder und Spalten zeigt das Fenster höchstens.
const SHOWN: usize = 12;

pub struct Build {
    pub path: PathBuf,
    pub layout: Layout,
    data: Result<memmap2::Mmap, String>,
    /// Erste gezeigte Zeile der Rohdaten
    at: u64,
    template: String,
    pub remember: bool,
    /// Dokument, das dieser Aufbau ersetzt
    pub replaces: Option<u64>,
    cache: Option<(Layout, Vec<Vec<String>>)>,
}

fn map(path: &Path) -> Result<memmap2::Mmap, String> {
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    // SAFETY: Die Datei wird nur gelesen, und Windows verhindert das Kürzen einer abgebildeten Datei.
    unsafe { memmap2::Mmap::map(&f) }.map_err(|e| e.to_string())
}

pub fn extension(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn ty_name(t: Ty) -> String {
    match t {
        Ty::Num(n) => n.name().into(),
        Ty::Time(s) => Stamp::ALL.iter().find(|x| x.0 == s).map_or("", |x| x.1).into(),
        Ty::Text(_) => "Text".into(),
        Ty::Skip(_) => "Überspringen".into(),
    }
}

impl Build {
    pub fn new(path: PathBuf, layout: Option<Layout>, replaces: Option<u64>) -> Self {
        let data = map(&path);
        Self { path, layout: layout.unwrap_or_default(), data, at: 0, template: String::new(), remember: true, replaces, cache: None }
    }

    /// Beispiel für automatische Bildschirmfotos
    pub fn demo(&mut self) {
        let f = |n: &str, unit: &str, ty, count, factor| Field { name: n.into(), unit: unit.into(), ty, count, factor, offset: 0.0 };
        self.layout = Layout {
            skip: 32,
            fields: vec![
                f("Zeit", "", Ty::Time(Stamp::UnixMs), 1, 1.0),
                f("Kraft", "kN", Ty::Num(Num::I16), 1, 0.01),
                f("", "", Ty::Skip(2), 1, 1.0),
                f("Kanal", "V", Ty::Num(Num::F32), 3, 1.0),
            ],
            ..Default::default()
        };
    }

    fn bytes(&self) -> &[u8] {
        self.data.as_deref().unwrap_or(&[])
    }

    pub fn show(&mut self, ctx: &Context, templates: &mut BTreeMap<String, Layout>) -> Option<bool> {
        let (mut keep, mut foot) = (true, None);
        kit::window(ctx, "Aufbau der Binärdatei", 900.0).min_width(880.0).resizable(true).open(&mut keep).show(ctx, |ui| {
            foot = self.ui(ui, templates);
        });
        if keep { foot } else { Some(false) }
    }

    fn ui(&mut self, ui: &mut Ui, templates: &mut BTreeMap<String, Layout>) -> Option<bool> {
        let len = self.bytes().len() as u64;
        let name = self.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if let Err(e) = &self.data {
            kit::error(ui, format!("{name} ist nicht lesbar: {e}"));
        }
        kit::row(ui, |ui| {
            ui.label(format!("{name}, {} Byte", thousands(len)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| self.templates(ui, templates));
        });
        ui.separator();
        ui.columns(2, |c| {
            let l = &mut self.layout;
            kit::prop(&mut c[0], "Vorspann", "Bytes am Anfang, die keine Messwerte sind", |ui| kit::wide(ui, super::num(&mut l.skip).range(0..=len).suffix(" Byte")));
            kit::prop(&mut c[0], "Nachspann", "Bytes am Ende, die keine Messwerte sind", |ui| kit::wide(ui, super::num(&mut l.tail).range(0..=len).suffix(" Byte")));
            kit::prop(&mut c[0], "Abtastrate", "Ergänzt eine Zeitspalte. 0: keine", |ui| kit::wide(ui, super::num(&mut l.rate).range(0.0..=1e12).suffix(" Hz")));
            let order = [(false, "Little Endian", "Niedrigstes Byte zuerst, üblich auf PCs"), (true, "Big Endian", "Höchstes Byte zuerst, üblich bei LabVIEW und vielen Geräten")];
            kit::prop(&mut c[1], "Bytefolge", "", |ui| kit::choice(ui, &mut l.big, &order));
            let place = [
                (false, "Zeile für Zeile", "Alle Felder einer Messung stehen beieinander: a1 b1 a2 b2 …"),
                (true, "Feld für Feld", "Erst alle Werte des ersten Felds, dann des nächsten: a1 a2 … b1 b2 …"),
            ];
            kit::prop(&mut c[1], "Anordnung", "", |ui| kit::choice(ui, &mut l.blocks, &place));
            kit::prop(&mut c[1], "Je Zeile", "Summe aller Felder", |ui| ui.label(format!("{} Byte", thousands(l.record()))));
        });
        ui.separator();
        self.fields(ui);
        ui.separator();
        let raw = self.raw(ui);
        ui.separator();
        self.preview(ui);
        let check = self.layout.check(len);
        let fit = self.layout.fit(len);
        match &check {
            Err(e) => kit::error(ui, e),
            Ok(()) if fit.rest > 0 => {
                kit::warn(ui, format!("{} Zeilen, am Ende bleiben {} Byte übrig. Vielleicht stimmen Vorspann oder Felder nicht.", thousands(fit.rows), fit.rest))
            }
            Ok(()) => kit::note(ui, format!("{} Zeilen, der Aufbau geht genau auf.", thousands(fit.rows))),
        }
        let ext = extension(&self.path);
        let what = if ext.is_empty() { "Dateien ohne Endung".to_owned() } else { format!(".{ext}-Dateien") };
        let hint = "Passt der Aufbau genau auf, öffnen sich solche Dateien künftig ohne Rückfrage.";
        kit::check(ui, &mut self.remember, &format!("Für {what} merken"), hint);
        let foot = kit::footer(ui, "Öffnen", check.is_ok());
        kit::stretched(ui, "rohdaten", raw);
        foot
    }

    fn templates(&mut self, ui: &mut Ui, templates: &mut BTreeMap<String, Layout>) {
        ui.menu_button("Vorlagen ⏷", |ui| {
            ui.set_min_width(260.0);
            let mut gone = None;
            for (n, l) in templates.iter() {
                ui.horizontal(|ui| {
                    if ui.button(n).on_hover_text("Diesen Aufbau übernehmen").clicked() {
                        self.layout = l.clone();
                        self.template = n.clone();
                        ui.close();
                    }
                    if ui.small_button("Löschen").clicked() {
                        gone = Some(n.clone());
                    }
                });
            }
            if templates.is_empty() {
                kit::note(ui, "Noch keine Vorlagen gespeichert.");
            }
            if let Some(n) = gone {
                templates.remove(&n);
            }
            ui.separator();
            ui.add(TextEdit::singleline(&mut self.template).hint_text("Name der Vorlage"));
            let n = self.template.trim().to_owned();
            let text = if templates.contains_key(&n) { "Vorlage überschreiben" } else { "Als Vorlage speichern" };
            if ui.add_enabled(!n.is_empty(), egui::Button::new(text)).clicked() {
                templates.insert(n, self.layout.clone());
                ui.close();
            }
        });
    }

    fn fields(&mut self, ui: &mut Ui) {
        let name = (ui.available_width() - 690.0).max(170.0);
        #[allow(non_snake_case)]
        let W: [f32; 6] = [name, 210.0, 62.0, 62.0, 80.0, 80.0];
        let dark = ui.visuals().dark_mode;
        let mut act = None;
        let cell = |ui: &mut Ui, w: f32, add: &mut dyn FnMut(&mut Ui)| {
            ui.allocate_ui_with_layout(vec2(w, 22.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_min_width(w);
                add(ui);
            });
        };
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            let heads = [("Feld", ""), ("Typ", ""), ("Anzahl", "So viele gleiche Werte hintereinander, jeder wird eine Spalte"), ("Einheit", ""), ("Faktor", "Messwert = Rohwert × Faktor + Versatz"), ("Versatz", "Messwert = Rohwert × Faktor + Versatz")];
            for ((t, hint), w) in heads.into_iter().zip(W) {
                cell(ui, w, &mut |ui| {
                    let r = ui.label(RichText::new(t).weak());
                    if !hint.is_empty() {
                        r.on_hover_text(hint);
                    }
                });
            }
        });
        let n = self.layout.fields.len();
        egui::ScrollArea::vertical().id_salt("felder").max_height(150.0).auto_shrink([false, true]).show(ui, |ui| {
            for (i, f) in self.layout.fields.iter_mut().enumerate() {
                ui.push_id(i, |ui| {
                    ui.horizontal(|ui| {
                        kit::swatch(ui, colors::series(i, dark));
                        let skip = matches!(f.ty, Ty::Skip(_));
                        cell(ui, W[0], &mut |ui| {
                            let hint = if skip { "wird nicht gezeigt".to_owned() } else { format!("Feld {}", i + 1) };
                            ui.add_enabled(!skip, TextEdit::singleline(&mut f.name).hint_text(hint).desired_width(W[0] - 12.0));
                        });
                        cell(ui, W[1], &mut |ui| ty_ui(ui, &mut f.ty, W[1]));
                        cell(ui, W[2], &mut |ui| _ = ui.add(super::num(&mut f.count).range(1..=65_536)));
                        let is_num = matches!(f.ty, Ty::Num(_));
                        cell(ui, W[3], &mut |ui| _ = ui.add_enabled(is_num, TextEdit::singleline(&mut f.unit).desired_width(W[3] - 12.0)));
                        cell(ui, W[4], &mut |ui| _ = ui.add_enabled(is_num, factor(&mut f.factor)));
                        cell(ui, W[5], &mut |ui| _ = ui.add_enabled(is_num, factor(&mut f.offset)));
                        for (t, hint, ok, a) in [("↑", "Nach oben", i > 0, 0), ("↓", "Nach unten", i + 1 < n, 1), ("×", "Feld entfernen", n > 1, 2)] {
                            if ui.add_enabled(ok, egui::Button::new(t).small()).on_hover_text(hint).clicked() {
                                act = Some((i, a));
                            }
                        }
                    });
                });
            }
        });
        let fields = &mut self.layout.fields;
        match act {
            Some((i, 0)) => fields.swap(i, i - 1),
            Some((i, 1)) => fields.swap(i, i + 1),
            Some((i, _)) => _ = fields.remove(i),
            None => {}
        }
        if ui.button("Feld hinzufügen").clicked() {
            let ty = fields.last().map_or(Ty::Num(Num::F64), |f| f.ty);
            fields.push(Field { ty, ..Default::default() });
        }
    }

    /// Rohdaten mit den Feldern in ihrer Farbe
    fn raw(&mut self, ui: &mut Ui) -> f32 {
        const LINE: f32 = 17.0;
        let len = self.bytes().len() as u64;
        // Kopfzeile der Rohdaten abziehen
        let rows = (((kit::stretch(ui, "rohdaten", 0.0) - kit::ROW - 4.0) / LINE) as u64).max(6);
        let last = len.div_ceil(HEX as u64).saturating_sub(rows);
        let dark = ui.visuals().dark_mode;
        kit::row(ui, |ui| {
            ui.label(RichText::new("Rohdaten").font(kit::bold(13.0)));
            ui.label(RichText::new("Blättern mit dem Mausrad. Ein Klick legt fest, wo die Messwerte beginnen.").weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for (t, to) in [("Ende", last), ("Beginn der Daten", self.layout.skip / HEX as u64), ("Anfang", 0)] {
                    if ui.small_button(t).clicked() {
                        self.at = to;
                    }
                }
            });
        });
        self.at = self.at.min(last);
        let font = FontId::monospace(12.5);
        let (line, char) = (LINE, 7.6);
        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), line * rows as f32), Sense::click());
        if r.hovered() {
            let d = ui.input(|i| i.smooth_scroll_delta().y);
            if d != 0.0 {
                // Lange Dateien: schneller mit Umschalt
                let step = if ui.input(|i| i.modifiers.shift) { 1000.0 } else { 0.2 };
                self.at = (self.at as f64 - (d * step) as f64).round().clamp(0.0, last as f64) as u64;
                ui.ctx().input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
            }
        }
        let paint = ui.painter().with_clip_rect(rect);
        let (hex, text) = (rect.min.x + char * 13.0, rect.min.x + char * (13.0 + HEX as f32 * 3.0 + 2.0));
        let (weak, ink) = (ui.visuals().weak_text_color(), ui.visuals().text_color());
        let mut under = None;
        for row in 0..rows {
            let from = (self.at + row) * HEX as u64;
            let y = rect.min.y + line * row as f32;
            if from >= len {
                break;
            }
            paint.text(pos2(rect.min.x, y), egui::Align2::LEFT_TOP, thousands(from), font.clone(), weak);
            for (k, b) in self.bytes()[from as usize..(from as usize + HEX).min(len as usize)].iter().enumerate() {
                let at = from + k as u64;
                let field = self.layout.field_at(at, len);
                let color = field.map_or(weak, |f| colors::series(f, dark));
                let cell = egui::Rect::from_min_size(pos2(hex + char * 3.0 * k as f32, y), vec2(char * 3.0, line));
                if field.is_some() {
                    paint.rect_filled(cell.shrink2(vec2(1.0, 1.0)), 2.0, color.gamma_multiply(0.22));
                }
                paint.text(pos2(cell.center().x, y + 1.0), egui::Align2::CENTER_TOP, format!("{b:02X}"), font.clone(), if field.is_some() { ink } else { weak });
                let c = if b.is_ascii_graphic() { *b as char } else { '·' };
                paint.text(pos2(text + char * k as f32, y + 1.0), egui::Align2::LEFT_TOP, c, font.clone(), weak);
                if r.hover_pos().is_some_and(|p| cell.contains(p)) {
                    under = Some((at, field));
                }
            }
        }
        if let Some((at, field)) = under {
            if r.clicked() {
                self.layout.skip = at;
            }
            let b = &self.bytes()[at as usize..];
            let mut t = format!("Byte {}", thousands(at));
            if let Some(f) = field {
                let name = &self.layout.fields[f].name;
                t += &if name.is_empty() { format!(", Feld {}", f + 1) } else { format!(", {name}") };
            }
            // Was an dieser Stelle stünde, hilft beim Erraten des Aufbaus.
            for n in [Num::I16, Num::U16, Num::I32, Num::U32, Num::F32, Num::F64, Num::I64] {
                if b.len() >= n.size() {
                    let mut out = vec![];
                    n.read(b, self.layout.big).put(&mut out);
                    t += &format!("\n{}: {}", n.name(), String::from_utf8_lossy(&out));
                }
            }
            r.on_hover_text_at_pointer(t);
        }
        rect.bottom()
    }

    fn preview(&mut self, ui: &mut Ui) {
        if self.cache.as_ref().is_none_or(|c| c.0 != self.layout) {
            let split = |l: String| {
                let o = crate::core::parse::split_offsets(l.as_bytes(), DELIM);
                o.windows(2).take(SHOWN).map(|w| l[w[0] as usize..w[1] as usize - 1].trim_matches('"').to_owned()).collect()
            };
            let rows = self.layout.preview(self.bytes(), PREVIEW).into_iter().map(split).collect();
            self.cache = Some((self.layout.clone(), rows));
        }
        let (Some((_, rows)), names) = (&self.cache, self.layout.names()) else { return };
        let more = names.len().saturating_sub(SHOWN);
        let extra = if more > 0 { format!(" der ersten {SHOWN} von {} Spalten", names.len()) } else { String::new() };
        ui.label(RichText::new(format!("Vorschau{extra}")).font(kit::bold(13.0)));
        egui::ScrollArea::horizontal().id_salt("vorschau").auto_shrink([false, true]).show(ui, |ui| {
            ui.set_min_height(18.0 * (PREVIEW + 1) as f32);
            egui::Grid::new("vorschau").striped(true).spacing([18.0, 2.0]).min_col_width(60.0).show(ui, |ui| {
                for n in names.iter().take(SHOWN) {
                    ui.label(RichText::new(n).weak());
                }
                ui.end_row();
                for r in rows {
                    for c in r {
                        ui.label(c);
                    }
                    ui.end_row();
                }
            });
        });
    }
}

/// Faktoren reichen von Milliardstel bis Millionen: Ziehen wäre zu grob, gezeigt wird die kürzeste Form.
fn factor(v: &mut f64) -> egui::DragValue<'_> {
    super::num(v).speed(0.0).custom_formatter(|v, _| format!("{v}").replace('.', ","))
}

fn ty_ui(ui: &mut Ui, t: &mut Ty, width: f32) {
    let length = matches!(t, Ty::Text(_) | Ty::Skip(_));
    ui.allocate_ui(vec2(if length { width - 82.0 } else { width - 12.0 }, 22.0), |ui| {
        kit::combo(ui, "typ", ty_name(*t), |ui| {
            for n in Num::ALL {
                ui.selectable_value(t, Ty::Num(n), n.name());
            }
            ui.separator();
            for (s, n) in Stamp::ALL {
                ui.selectable_value(t, Ty::Time(s), n);
            }
            ui.separator();
            let size = t.size() as u32;
            if ui.selectable_label(matches!(t, Ty::Text(_)), "Text fester Länge").clicked() {
                *t = Ty::Text(size);
            }
            if ui.selectable_label(matches!(t, Ty::Skip(_)), "Überspringen").clicked() {
                *t = Ty::Skip(size);
            }
        })
    });
    if let Ty::Text(n) | Ty::Skip(n) = t {
        ui.add(super::num(n).range(1..=1_000_000).suffix(" B"));
    }
}

/// Kurzer Name der Quelle für die Statuszeile
pub fn label(o: &Origin) -> &'static str {
    match o {
        Origin::Binary(_) => "Binärdatei",
        Origin::Part { kind, .. } => match kind {
            Kind::Gzip => "GZIP",
            Kind::Zstd => "Zstandard",
            Kind::Zip => "ZIP",
            Kind::Excel => "Excel",
            Kind::Parquet => "Parquet",
            Kind::Mat => "MATLAB",
            Kind::Hdf => "HDF5",
            Kind::Text | Kind::Binary => "Datei",
        },
    }
}

/// Vorschlag für den Namen beim Speichern als CSV
pub fn csv_name(name: &str) -> String {
    let safe: String = name.replace(" · ", " - ").chars().map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let mut s = safe.trim_end_matches(" …").to_owned();
    for e in [".gz", ".zst", ".csv"] {
        s = s.strip_suffix(e).unwrap_or(&s).to_owned();
    }
    s + ".csv"
}

pub fn hint(o: &Origin, size: u64) -> String {
    let more = if matches!(o, Origin::Binary(_)) { "\nEin Klick ändert den Aufbau." } else { "" };
    format!("Beim Öffnen in eine Tabelle übersetzt, {}. Die Datei selbst bleibt unverändert, gespeichert wird als CSV.{more}", size_text(size))
}
