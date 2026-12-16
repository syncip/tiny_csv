//! Berechnete und gefilterte Spalten, auch in mehreren Dateien zugleich

use super::*;

impl App {
    /// Offene Dateien für die Auswahl in Fenstern.
    pub(super) fn file_items(&self, doc: u64) -> Vec<crate::ui::FileItem> {
        let same = self.chart.peers(doc);
        let ready = self.open.iter().filter(|o| o.doc.ready());
        ready.map(|o| crate::ui::FileItem { id: o.doc.id, name: o.doc.name.clone(), same: same.contains(&o.doc.id) }).collect()
    }

    /// Gewählte Dateien mit der Stelle der Spalte, die in `doc` an Position `col` steht.
    pub(super) fn places(&self, doc: u64, col: usize, files: &HashSet<u64>) -> Vec<(usize, Option<usize>)> {
        let key = self.pos(doc).and_then(|i| Names::new(&self.open[i].doc.view).keys.get(col).cloned()).unwrap_or_default();
        let chosen = (0..self.open.len()).filter(|&k| files.contains(&self.open[k].doc.id) && self.open[k].doc.ready());
        chosen.map(|k| (k, if self.open[k].doc.id == doc { Some(col) } else { Names::new(&self.open[k].doc.view).find(&key) })).collect()
    }

    /// Legt die Formelspalte in allen gewählten Dateien an, oder in keiner, wenn sie irgendwo nicht passt.
    pub(super) fn add_formula(&mut self, f: &FormulaDialog) -> Result<usize, String> {
        let key = self.pos(f.doc).and_then(|i| Names::new(&self.open[i].doc.view).keys.get(f.col).cloned()).unwrap_or_default();
        let what = Redo::Formula { text: f.text.clone(), name: f.name.clone(), place: f.place };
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
                let virt = d.view.virt.len() as u32 - 1;
                self.made.push(Made { doc: d.id, virt, note: String::new(), recipe: Recipe { key: key.clone(), what: what.clone() } });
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
                made: Some(Recipe { key: key.clone(), what: what.clone() }),
                job: Job::spawn("Spalte berechnen", move |p| calc::column_values(&view, &text, p)),
            });
        }
        self.share(f.doc, f.col, &f.files, what);
        Ok(places.len())
    }

    /// Merkt sich eine Spalte, die in allen Dateien mit gleichem Kopf entstanden ist.
    pub(super) fn share(&mut self, doc: u64, col: usize, files: &HashSet<u64>, what: Redo) {
        let Some(i) = self.pos(doc).filter(|_| !self.replaying) else { return };
        let Some(key) = Names::new(&self.open[i].doc.view).keys.get(col).cloned() else { return };
        // Nur offene Dateien zählen, auch wenn das Diagramm von einer gerade geschlossenen noch nichts weiß.
        if self.chart.peers(doc).iter().all(|p| files.contains(p) || self.pos(*p).is_none()) {
            self.shared.push(Shared { key, files: files.clone(), what });
        }
    }

    /// Berechnet gefilterte Spalten in den gewählten Dateien.
    pub(super) fn run_filter(&mut self, f: &FilterDialog) {
        let Some(i) = self.pos(f.doc) else { return };
        let name = self.open[i].doc.view.col_name(f.col);
        let key = Names::new(&self.open[i].doc.view).keys.get(f.col).cloned().unwrap_or_default();
        let what = Redo::Filter { steps: f.steps.clone(), rate: f.rate, place: f.place };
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
                    made: Some(Recipe { key: key.clone(), what: what.clone() }),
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
        self.share(f.doc, f.col, &f.files, what);
    }

    pub(super) fn add_summary(&mut self, i: usize, f: &str, n: &str, all: bool) {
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
}
