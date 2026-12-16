//! Fenster und Rückfragen: Exportieren, Formel, Filter, Einlesen, Verknüpfen, Info und Bestätigungen

use super::*;

impl App {
    pub(super) fn dialogs(&mut self, ctx: &Context) {
        self.source_dialogs(ctx);
        self.export_dialog(ctx);
        self.formula_dialog(ctx);
        self.filter_dialog(ctx);
        self.link_dialog(ctx);
        self.study_dialogs(ctx);
        self.import_dialog(ctx);
        self.about_dialog(ctx);
        self.confirm_dialog(ctx);
        self.save_check_dialog(ctx);
    }

    /// Rückfragen zum Inhalt einer Datei, eine nach der anderen
    pub(super) fn source_dialogs(&mut self, ctx: &Context) {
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

    pub(super) fn open_export(&mut self) {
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

    pub(super) fn export_dialog(&mut self, ctx: &Context) {
        let Some(mut e) = self.export.take() else { return };
        let Some(i) = self.pos(e.doc) else { return };
        let (nr, nc) = (self.open[i].doc.view.n_data_rows().max(1), self.open[i].doc.view.n_cols());
        let (mut keep, mut foot) = (true, None);
        kit::window(ctx, "Exportieren", 440.0).open(&mut keep).show(ctx, |ui| {
            let (w, o) = (120.0, &mut e.opts);
            kit::prop_w(ui, w, "Format", "", |ui| {
                kit::combo(ui, "ef", o.out.name(), |ui| {
                    for x in [Out::Csv, Out::Parquet, Out::Xlsx] {
                        ui.selectable_value(&mut o.out, x, x.name());
                    }
                })
            });
            if o.out == Out::Csv {
                kit::prop_w(ui, w, "Trennzeichen", "", |ui| delim_combo(ui, "ed", &mut o.delim));
                kit::prop_w(ui, w, "Dezimaltrenner", "", |ui| decimal_combo(ui, "ez", &mut o.decimal));
                kit::prop_w(ui, w, "Kodierung", "", |ui| enc_combo(ui, "ek", &mut o.enc));
                kit::prop_w(ui, w, "", "", |ui| {
                    let hint = "Schreibt eine unsichtbare Kennung an den Dateianfang, damit Excel Umlaute und Sonderzeichen richtig anzeigt. Nur bei UTF-8 nötig.";
                    ui.add_enabled_ui(o.enc == Enc::Utf8, |ui| kit::check(ui, &mut o.bom, "Für Excel kennzeichnen (BOM)", hint));
                });
            }
            if o.out != Out::Parquet {
                let hint = "Übernimmt die Angaben über der Tabelle, zum Beispiel Datum, Prüfer und Parameter. Ausgeschaltet beginnt die Datei mit der Kopfzeile.";
                kit::prop_w(ui, w, "Metadaten", "", |ui| kit::check(ui, &mut o.meta, "Zeilen vor der Tabelle mitschreiben", hint));
            }
            {
                let (n, all, (a, b), max) = ("Datenzeilen", &mut e.all_rows, (&mut e.rows.0, &mut e.rows.1), nr);
                kit::prop_w(ui, w, n, "", |ui| {
                    kit::check(ui, all, "alle", "Exportiert alle Datenzeilen. Ausschalten, um einen Bereich von Zeilen anzugeben.");
                    ui.add_enabled_ui(!*all, |ui| {
                        let low = *a;
                        kit::span(ui, |ui, k| if k == 0 { ui.add(crate::ui::num(a).range(1..=max)) } else { ui.add(crate::ui::num(b).range(low..=max)) })
                    });
                });
            }
            kit::prop_w(ui, w, "Spalten", "", |ui| {
                kit::check(ui, &mut e.all_cols, "alle", "Exportiert alle Spalten. Ausschalten, um einen Bereich von Spalten anzugeben.");
                ui.add_enabled_ui(!e.all_cols, |ui| {
                    let (a, b) = (&mut e.cols.0, &mut e.cols.1);
                    let low = *a;
                    kit::span(ui, |ui, k| if k == 0 { ui.add(crate::ui::num(a).range(1..=nc)) } else { ui.add(crate::ui::num(b).range(low..=nc)) })
                });
            });
            kit::prop_w(ui, w, "Ausdünnen", "1 schreibt jede Zeile, 10 nur jede zehnte.", |ui| {
                kit::wide(ui, crate::ui::num(&mut e.opts.step).range(1..=1_000_000).prefix("jede ").suffix(". Zeile"))
            });
            match e.opts.out {
                Out::Csv if e.opts.delim == b',' && e.opts.decimal == b',' => {
                    kit::note(ui, "Komma ist Trennzeichen und Dezimaltrenner zugleich. Zahlen werden deshalb in Anführungszeichen gesetzt.");
                }
                Out::Csv => {}
                Out::Parquet => kit::note(ui, "Zahlen, Zeitangaben und Text bekommen ihren eigenen Typ. Einheiten stehen in den Metadaten der Datei."),
                Out::Xlsx => kit::note(ui, "Zahlen und Zeitangaben werden zu Excel-Werten. Eine Mappe fasst höchstens 1.048.576 Zeilen."),
            }
            foot = kit::footer(ui, "Speichern unter …", true);
        });
        if foot == Some(false) {
            return;
        }
        let go = foot.is_some();
        if go {
            let d = &self.open[i].doc;
            let out = e.opts.out;
            let mut dlg = match out {
                Out::Csv => rfd::FileDialog::new().add_filter("CSV", &["csv", "tsv", "txt"]),
                _ => rfd::FileDialog::new().add_filter(out.name(), &[out.ext()]),
            };
            let name = if d.origin.is_some() || out != Out::Csv { files::csv_name(&d.name) } else { d.name.clone() };
            let name = if out == Out::Csv { name } else { Path::new(&name).with_extension(out.ext()).to_string_lossy().into_owned() };
            dlg = dlg.set_file_name(name);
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

    pub(super) fn formula_dialog(&mut self, ctx: &Context) {
        let Some(mut f) = self.formula.take() else { return };
        let Some(i) = self.pos(f.doc) else { return };
        let v = &self.open[i].doc.view;
        let mut keep = true;
        let (mut go, mut foot) = (false, None);
        let files = self.file_items(f.doc);
        kit::window(ctx, "Berechnete Spalte", 700.0).open(&mut keep).show(ctx, |ui| {
            let w = ui.available_width();
            let r = crate::ui::complete::formula_edit(ui, FormulaDialog::field(), &mut f.text, w, &self.open[i].doc, true);
            go = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            kit::row(ui, |ui| {
                if ui.button("Spalte einfügen").on_hover_text("Öffnet die Liste der Spalten. Weitertippen filtert sie.").clicked() {
                    f.text.push('[');
                    crate::ui::complete::focus_end(ui.ctx(), FormulaDialog::field(), &f.text);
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
            crate::ui::pick_files(ui, "Anlegen in", &files, f.doc, &mut f.files);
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

    pub(super) fn filter_dialog(&mut self, ctx: &Context) {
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
            crate::ui::chart::steps_ui(ui, &mut f.steps, f.rate, None, |_| {});
            if f.steps.iter().any(Step::needs_rate) {
                let mut auto = f.rate.is_none();
                let hint = "Berechnet die Abtastrate aus den Abständen der X-Werte. Ausschalten, um sie selbst einzutragen.";
                if kit::check_row(ui, &mut auto, "Abtastrate aus der X-Achse des Diagramms", hint).changed() {
                    f.rate = (!auto).then_some(1000.0);
                }
                if let Some(r) = &mut f.rate {
                    kit::prop(ui, "Abtastrate", "", |ui| kit::wide(ui, crate::ui::num(r).range(1e-9..=1e12).suffix(" Hz")));
                }
            }
            ui.separator();
            f.place.ui(ui, &name, "Spalte ersetzen");
            crate::ui::pick_files(ui, "Anwenden in", &files, f.doc, &mut f.files);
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

    pub(super) fn link_dialog(&mut self, ctx: &Context) {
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

    pub(super) fn study_dialogs(&mut self, ctx: &Context) {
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

    pub(super) fn import_dialog(&mut self, ctx: &Context) {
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

    pub(super) fn about_dialog(&mut self, ctx: &Context) {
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

    pub(super) fn confirm_dialog(&mut self, ctx: &Context) {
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
}
