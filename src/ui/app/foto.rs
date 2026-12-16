//! Automatische Bildschirmfotos für die Dokumentation (`--foto`)

use super::*;

impl App {
    /// Führt die Schritte für ein automatisches Bildschirmfoto aus.
    pub(super) fn run_script(&mut self, ctx: &Context) {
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
                    "punkte" | "einrasten" => crate::ui::chart::Form::Scatter,
                    "balken" => crate::ui::chart::Form::Bar,
                    "histogramm" => crate::ui::chart::Form::Histogram,
                    "spektrum" => crate::ui::chart::Form::Spectrum,
                    _ => crate::ui::chart::Form::Line,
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
        if mode == "dazu" && frames == 60
            && let Some(p) = self.script.as_mut().and_then(|s| s.later.take())
        {
            self.open_path(&p);
        }
        if mode == "verknuepft" && frames > 20
            && let Some(l) = &mut self.link
        {
            l.confirm = !l.busy();
        }
        if frames == 2 && mode == "zeitformat" {
            self.open_import(Some(0));
        }
        if frames == 2 && mode == "formel" {
            self.formula = Some(FormulaDialog::new(&self.open[0].doc, 1, self.open.iter().map(|o| o.doc.id).collect(), true));
        }
        if let (20, "formel", Some(f)) = (frames, mode.as_str(), &mut self.formula) {
            f.text = "2 * [kraft".into();
            crate::ui::complete::focus_end(ctx, FormulaDialog::field(), &f.text);
        }
        self.open.iter_mut().filter_map(|o| o.surface.as_mut()).for_each(|s| s.demo(&mode, frames));
        if mode == "suchen" && frames == 30 {
            self.col_filter = "Kr".into();
            crate::ui::complete::focus_end(ctx, egui::Id::unique("spalte_suchen"), &self.col_filter);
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
