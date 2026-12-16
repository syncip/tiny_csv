//! Menüband, Reiter, Suchleiste, Formelzeile, Spaltenliste und Statusleiste

use super::*;

impl App {
    /// Ansichten als Reiter, rechts Info und Farbschema
    pub(super) fn views(&mut self, ui: &mut Ui) {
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
                if let Some(b) = self.updater.badge()
                    && ui.button(b).clicked()
                {
                    self.about = true;
                }
            });
        });
    }

    pub(super) fn ribbon(&mut self, ui: &mut Ui) {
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
                            let hint = "Dateien, Einleseeinstellungen, berechnete Spalten und Diagramm in einer Datei festhalten, um später weiterzumachen";
                            if ui.add_enabled(cur.is_some() && idle, egui::Button::new("Auswertung speichern …")).on_hover_text(hint).clicked() {
                                self.start_save_evaluation();
                            }
                            if ui.button("Auswertung öffnen …").on_hover_text("Öffnet die Dateien einer gespeicherten Auswertung und stellt alles wieder her.").clicked() {
                                let f = rfd::FileDialog::new().add_filter("Auswertung", &[auswertung::EXT]);
                                if let Some(p) = f.pick_file() {
                                    self.open_path(&p);
                                }
                            }
                            ui.separator();
                            if ui.button("Binärdatei öffnen …").on_hover_text("Du legst selbst fest, wie die Datei aufgebaut ist.").clicked() {
                                self.pick_binary();
                            }
                            if let Some(i) = cur.filter(|i| matches!(self.open[*i].doc.origin, Some(Origin::Binary(_))))
                                && ui.button("Aufbau dieser Datei ändern …").clicked()
                            {
                                self.open_build(i);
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

    pub(super) fn table_ribbon(&mut self, ui: &mut Ui, i: usize) {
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

    pub(super) fn tabs(&mut self, ui: &mut Ui) {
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

    pub(super) fn tab_list(&mut self, ui: &mut Ui, close: &mut Option<u64>) {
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

    pub(super) fn find_bar(&mut self, ui: &mut Ui) {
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

    pub(super) fn status(&mut self, ui: &mut Ui) {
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

    pub(super) fn column_panel(&mut self, ui: &mut Ui) {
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
                if crate::ui::axis_picker(ui, "Spalte", &d.view, &mut x, "Zeilennummer") {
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
                if f.is_empty() { (0..n).collect() } else { (0..n).filter(|&c| crate::ui::matches(&name(c), f)).take(5000).collect() };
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

    /// Zellname, Funktionen und Formel oder Inhalt der aktiven Zelle, angeordnet wie in Excel.
    pub(super) fn formula_bar(&mut self, ui: &mut Ui, i: usize) {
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
            let r = crate::ui::complete::formula_edit(ui, egui::Id::unique("formelfeld"), &mut self.bar.text, w, d, false);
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

    pub(super) fn welcome(&mut self, ui: &mut Ui) {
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
}
