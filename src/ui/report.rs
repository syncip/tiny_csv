//! Protokoll: hält fest, woher die Daten stammen und was mit ihnen geschehen ist.

use super::app::{delim_name, thousands};
use super::kit;
use crate::core::calc::letters;
use crate::core::detect::Enc;
use crate::core::doc::Document;
use crate::core::job::{Job, Poll};
use crate::core::parse::civil_from_days;
use crate::core::source::size_text;
use crate::core::view::{ColSrc, RowSrc};
use eframe::egui::{self, Context};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Fenster „Protokoll“
pub struct Report {
    comment: String,
    /// Prüfsummen der Dateien nach Pfad
    sums: HashMap<PathBuf, Result<String, String>>,
    job: Option<(PathBuf, Job<Option<Result<String, String>>>)>,
}

pub enum Done {
    Close,
    Save(String),
}

/// Zeitpunkt in Weltzeit
fn stamp(t: SystemTime) -> String {
    let s = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (y, m, d) = civil_from_days((s / 86400) as i64);
    format!("{d:02}.{m:02}.{y} {:02}:{:02}:{:02} UTC", s / 3600 % 24, s / 60 % 60, s % 60)
}

/// SHA-256 der Datei auf der Platte, so wie andere Programme sie auch berechnen
fn checksum(path: &Path, p: &crate::core::job::Progress) -> Option<Result<String, String>> {
    use std::io::Read;
    let go = || -> std::io::Result<Option<String>> {
        let mut f = std::fs::File::open(path)?;
        p.total.store(f.metadata()?.len(), std::sync::atomic::Ordering::Relaxed);
        let (mut h, mut buf) = (Sha256::new(), vec![0u8; 1 << 20]);
        loop {
            if p.cancelled() {
                return Ok(None);
            }
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            p.add(n as u64);
        }
        Ok(Some(h.finalize().iter().fold(String::new(), |s, b| s + &format!("{b:02x}"))))
    };
    go().map_err(|e| e.to_string()).transpose()
}

impl Report {
    pub fn new() -> Self {
        Self { comment: String::new(), sums: HashMap::new(), job: None }
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// `curves` beschreibt das Diagramm.
    pub fn show(&mut self, ctx: &Context, docs: &[&Document], curves: &[String]) -> Option<Done> {
        if let Some((path, j)) = &self.job {
            match j.poll() {
                Poll::Ready(r) => {
                    self.sums.insert(path.clone(), r.unwrap_or(Err("abgebrochen".into())));
                    self.job = None;
                }
                Poll::Failed => {
                    self.sums.insert(path.clone(), Err("nicht lesbar".into()));
                    self.job = None;
                }
                Poll::Pending => ctx.request_repaint_after(std::time::Duration::from_millis(50)),
            }
        }
        if self.job.is_none() {
            if let Some(d) = docs.iter().find(|d| !d.made() && !self.sums.contains_key(&d.path)) {
                let p = d.path.clone();
                self.job = Some((p.clone(), Job::spawn("Prüfsumme berechnen", move |j| checksum(&p, j))));
            }
        }
        let mut text = self.text(docs, curves);
        let (mut keep, mut foot) = (true, None);
        kit::window(ctx, "Protokoll", 760.0).resizable(true).open(&mut keep).show(ctx, |ui| {
            kit::note(ui, "Hält fest, woher die Daten stammen und was mit ihnen geschehen ist. So bleibt eine Auswertung auch später nachvollziehbar.");
            ui.add(egui::TextEdit::multiline(&mut self.comment).hint_text("Bemerkung, zum Beispiel Prüfling, Bediener, Versuchsbedingungen oder Auffälliges").desired_rows(2).desired_width(f32::INFINITY));
            let h = kit::stretch(ui, "protokoll", 340.0);
            let out = egui::ScrollArea::both().id_salt("protokoll").max_height(h).min_scrolled_height(h).auto_shrink(false).show(ui, |ui| {
                let font = egui::TextStyle::Monospace;
                // Markieren geht, ändern nicht: Änderungen an `text` verfallen mit dem Bild.
                ui.add(egui::TextEdit::multiline(&mut text).font(font).desired_width(f32::INFINITY).frame(egui::Frame::NONE));
            });
            let bottom = out.inner_rect.bottom();
            if let Some((p, _)) = &self.job {
                kit::note(ui, format!("Prüfsumme von {} wird berechnet …", p.file_name().unwrap_or_default().to_string_lossy()));
            }
            if kit::buttons(ui, &[("In die Zwischenablage", "Kopiert das ganze Protokoll.", true)]).is_some() {
                ui.ctx().copy_text(self.text(docs, curves));
            }
            foot = kit::footer(ui, "Speichern unter …", self.job.is_none());
            kit::stretched(ui, "protokoll", bottom);
        });
        match foot {
            Some(true) => Some(Done::Save(self.text(docs, curves))),
            Some(false) => Some(Done::Close),
            None => (!keep).then_some(Done::Close),
        }
    }

    pub fn text(&self, docs: &[&Document], curves: &[String]) -> String {
        let mut t = String::from("# Protokoll der Auswertung\n\n");
        _ = writeln!(t, "- Erstellt: {}\n- Programm: tiny_csv {}", stamp(SystemTime::now()), env!("CARGO_PKG_VERSION"));
        if !self.comment.trim().is_empty() {
            _ = write!(t, "\n## Bemerkung\n\n{}\n", self.comment.trim());
        }
        for d in docs {
            _ = write!(t, "\n## Datei: {}\n\n", d.name);
            self.file(&mut t, d);
        }
        if !curves.is_empty() {
            t += "\n## Diagramm\n\n";
            curves.iter().for_each(|c| _ = writeln!(t, "- {c}"));
        }
        t
    }

    fn file(&self, t: &mut String, d: &Document) {
        let v = &d.view;
        if d.made() {
            t.push_str("- Herkunft: Ergebnis einer Auswertung in tiny_csv, keine Messdatei\n");
        } else {
            _ = writeln!(t, "- Pfad: {}", d.path.display());
            if let Ok(m) = std::fs::metadata(&d.path) {
                let time = m.modified().map_or(String::new(), |m| format!(", geändert {}", stamp(m)));
                _ = writeln!(t, "- Größe: {}{time}", size_text(m.len()));
            }
            let sum = self.sums.get(&d.path).map_or("wird berechnet", |s| s.as_ref().map_or_else(|e| e.as_str(), String::as_str));
            _ = writeln!(t, "- SHA-256: {sum}");
        }
        let f = &v.fmt;
        let enc = if f.enc == Enc::Utf8 { "UTF-8" } else { "ANSI (Windows-1252)" };
        _ = writeln!(t, "- Eingelesen: {}, Dezimaltrenner {}, {enc}", delim_name(f.delim).trim_end_matches([' ', ';', ',', '|']), if f.decimal == b',' { "Komma" } else { "Punkt" });
        let head = f.header_row.map_or("keine Kopfzeile".to_owned(), |h| format!("Kopfzeile {}", h + 1));
        let unit = f.unit_row.map_or(String::new(), |u| format!(", Einheiten in Zeile {}", u + 1));
        _ = writeln!(t, "- Aufbau: {head}{unit}, Daten ab Zeile {}", f.data_start + 1);
        _ = writeln!(t, "- Umfang: {} Datenzeilen, {} Spalten", thousands(v.n_data_rows()), thousands(v.n_cols() as u64));
        let mut done = vec![];
        for (rule, cols) in v.invalid.list() {
            let mut w = vec![];
            if !rule.codes.is_empty() {
                w.push(format!("Ersatzwerte {}", rule.codes.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(", ")));
            }
            w.extend(rule.min.map(|m| format!("unter {m}")));
            w.extend(rule.max.map(|m| format!("über {m}")));
            let then = rule.fill.map_or("als Lücke".to_owned(), |f| format!("ersetzt durch {f}"));
            let names: Vec<String> = cols.iter().take(6).filter_map(|c| v.col_pos(*c)).map(|c| v.col_name(c)).collect();
            let rest = if cols.len() > 6 { format!(" und {} weitere", cols.len() - 6) } else { String::new() };
            done.push(format!("Ungültig: {} {then}, in {}{rest}", w.join(", "), names.join(", ")));
        }
        for r in v.rules.iter() {
            let place = r.col.and_then(|c| v.col_pos(c)).map_or("allen Spalten".to_owned(), |c| format!("„{}“", v.col_name(c)));
            done.push(format!("Ersetzt: „{}“ durch „{}“ in {place}", r.find, r.replace));
        }
        for c in 0..v.n_cols() {
            let ColSrc::Virt(k) = v.col_src(c) else { continue };
            let name = format!("Spalte {} „{}“", letters(c), v.col_name(c));
            let how = match d.column_formula(c) {
                Some((f, _)) => format!("Formel {f}"),
                None if v.virt[k as usize].note.is_empty() => "von Hand eingefügt".to_owned(),
                None => v.virt[k as usize].note.clone(),
            };
            done.push(format!("{name}: {how}"));
        }
        if let Some(cols) = &v.cols {
            let left = (0..v.cols_base as u32).filter(|i| !cols.contains(&ColSrc::Orig(*i))).count();
            if left > 0 {
                done.push(format!("{left} Spalten gelöscht"));
            }
        }
        if let Some(rows) = &v.rows {
            let (mut new, mut old) = (0, 0);
            rows.pieces.iter().for_each(|p| if p.new { new += p.len } else { old += p.len });
            let gone = v.index.rows().saturating_sub(old);
            if gone > 0 {
                done.push(format!("{} Zeilen gelöscht", thousands(gone)));
            }
            if new > 0 {
                done.push(format!("{} Zeilen eingefügt", thousands(new)));
            }
        }
        let edits: usize = v.edits.iter().filter(|e| matches!(e.0, RowSrc::Orig(_))).map(|e| e.1.len()).sum();
        if edits > 0 {
            done.push(format!("{} Zellen von Hand geändert oder berechnet", thousands(edits as u64)));
        }
        if done.is_empty() {
            t.push_str("- Bearbeitung: keine\n");
        } else {
            t.push_str("- Bearbeitung:\n");
            done.iter().for_each(|e| _ = writeln!(t, "  - {e}"));
        }
    }
}
