//! Menüband des Diagramms, Hinweise darüber, Leiste darunter und Seitenleiste mit Kurven, Vorverarbeitung und Kennwerten

use super::*;

impl Chart {
    /// Gruppen im Menüband für Diagramme; `true` verlangt das Fenster zum Auswerten der Kurven.
    pub fn ribbon(&mut self, ui: &mut Ui, table: &mut bool, docs: &[&Document]) -> bool {
        kit::group(ui, "Diagrammtyp", |ui| {
            let form = self.form;
            let mut pick = |ui: &mut Ui, list: &[(Form, icons::Icon, &str)]| {
                for (f, icon, n) in list {
                    if kit::small(ui, icon, n, form == *f).clicked() {
                        self.form = *f;
                        self.fit = true;
                    }
                }
            };
            kit::column(ui, |ui| {
                pick(ui, &[(Form::Line, icons::LINE, "Linie"), (Form::Scatter, icons::SCATTER, "Punkte"), (Form::Bar, icons::BAR, "Balken")]);
            });
            kit::column(ui, |ui| {
                pick(ui, &[(Form::Histogram, icons::HISTOGRAM, "Histogramm"), (Form::Spectrum, icons::SPECTRUM, "Spektrum")]);
                if form == Form::Histogram {
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        ui.label("Klassen ");
                        ui.add(crate::ui::num(&mut self.bins).range(2..=2000));
                    });
                } else if kit::small(ui, icons::SCATTER, "Messpunkte", self.markers).on_hover_text("Punkte auf Linien zeigen").clicked() {
                    self.markers = !self.markers;
                }
            });
        });
        kit::group(ui, "Aufteilung", |ui| {
            let now = self.stacking();
            kit::column(ui, |ui| {
                for (s, icon, n) in [
                    (Stack::Together, icons::ONE, "Ein Bild"),
                    (Stack::Unit, icons::PER_UNIT, "Je Einheit"),
                    (Stack::Column, icons::PER_COLUMN, "Je Spalte"),
                ] {
                    if kit::small(ui, icon, n, now == s).on_hover_text("Mehrere Diagramme untereinander teilen sich die X-Achse.").clicked() {
                        self.stack = Some(s);
                        self.fit = true;
                    }
                }
            });
            ui.add_enabled_ui(matches!(self.form, Form::Line | Form::Scatter), |ui| {
                let own = self.own_axes() != (OwnY::Shared, false);
                let hint = "Mehrere Y-Achsen, je Einheit oder je Kurve, und eine eigene X-Achse je Datei";
                let b = kit::big(ui, icons::AXES, "Achsen\n⏷", own).on_hover_text(hint);
                kit::panel(&b, "achsen", |ui| self.axes_menu(ui));
            });
        });
        kit::group(ui, "Ansicht", |ui| {
            if kit::big(ui, icons::FIT, "Alles\nzeigen", false).on_hover_text("Auch per Doppelklick ins Diagramm").clicked() {
                self.fit = true;
            }
            let wheel = "Geht auch mit dem Mausrad, mit Strg nur in X, mit Umschalt nur in Y";
            kit::column(ui, |ui| {
                let hint =
                    "Rechteck mit der linken Maustaste aufziehen. Mit der rechten Maustaste geht das immer, die mittlere verschiebt die Ansicht.";
                if kit::small(ui, icons::REGION, "Ausschnitt", self.box_zoom).on_hover_text(hint).clicked() {
                    self.box_zoom = !self.box_zoom;
                }
                let hint = "Passt Y an die Werte im sichtbaren X-Bereich an";
                if kit::small(ui, icons::FIT_Y, "Höhe", false).on_hover_text(hint).clicked() {
                    self.fit_y = true;
                }
                if kit::small(ui, icons::IMPORT, "Tabelle", *table).on_hover_text("Tabelle unter dem Diagramm zeigen").clicked() {
                    *table = !*table;
                }
            });
            kit::column(ui, |ui| {
                if kit::icon(ui, icons::ZOOM_IN, false).on_hover_text(format!("Größer. {wheel}")).clicked() {
                    self.zoom = 1.4;
                }
                if kit::icon(ui, icons::ZOOM_OUT, false).on_hover_text(format!("Kleiner. {wheel}")).clicked() {
                    self.zoom = 1.0 / 1.4;
                }
            });
        });
        let at = self.series.iter().position(|s| Some(s.id) == self.selected).or((!self.series.is_empty()).then_some(0));
        kit::group(ui, "Kurven", |ui| {
            kit::column(ui, |ui| {
                let hint = "Glätten, Tiefpass, Hochpass, Ausreißer und mehr. Einstellen und entfernen rechts unter „Vorverarbeitung“.";
                let used = at.is_some_and(|i| !self.series[i].steps.is_empty());
                let b = ui.add_enabled_ui(at.is_some(), |ui| kit::small(ui, icons::FILTER, "Filter ⏷", used)).inner.on_hover_text(hint);
                if let Some(i) = at {
                    let picked = kit::menu(&b, |ui| {
                        ui.label(RichText::new(format!("Für „{}“", self.series[i].name)).weak());
                        step_menu(ui, self.series[i].auto_rate)
                    });
                    if let Some(Some(step)) = picked {
                        self.selected = Some(self.series[i].id);
                        self.series[i].steps.push(step);
                        self.series[i].stale = true;
                        self.propagate(i);
                    }
                }
                let hint = "Werte auswählen, die im Mittel Null sein sollen: Rahmen ziehen oder Punkte anklicken. Gilt für die gewählte Kurve.";
                let can = at.is_some() && self.can_pick() && self.best.is_none();
                let b = ui.add_enabled_ui(can, |ui| kit::small(ui, icons::ZERO, "Nullabgleich", self.picking())).inner;
                if b.on_hover_text(hint).clicked() {
                    match at {
                        Some(i) if !self.picking() => self.pick_zero(i),
                        _ => self.stop_picking(),
                    }
                }
                let can = self.fittable();
                if bestfit::button(ui, self.best.is_some(), can) {
                    if self.best.is_some() { self.close_fit(false) } else { self.open_fit() }
                }
            });
            ui.add_enabled_ui(self.can_pick(), |ui| {
                let hint = "Kurve mit der Maus ziehen, um sie auszurichten. Geht auch ohne diesen Schalter mit gedrückter Umschalttaste. \
                            Die mittlere Maustaste verschiebt weiterhin die Ansicht. \
                            Nullabgleich und Best-Fit gehen vor: Sie setzen das Verschieben von Hand zurück.";
                kit::column(ui, |ui| {
                    if kit::small(ui, icons::MOVE, "Verschieben", self.moving).on_hover_text(hint).clicked() {
                        self.moving = !self.moving;
                        self.marks = None;
                        self.cursors = None;
                        self.stop_picking();
                    }
                    let hint = "Macht alle Verschiebungen auf einmal rückgängig, auch die aus dem Best-Fit: Jede Kurve und Achse liegt \
                                wieder an ihrem Platz. Der Nullabgleich bleibt. Strg+Z holt die Verschiebungen zurück.";
                    let b = ui.add_enabled_ui(self.displaced(), |ui| kit::small(ui, icons::UNDO, "Rückgängig", false)).inner;
                    if b.on_hover_text(hint).on_disabled_hover_text("Es ist nichts verschoben.").clicked() {
                        self.reset_moves();
                    }
                    let special = self.lock != Lock::Free;
                    let b = kit::small(ui, icons::SNAP, "Optionen ⏷", special).on_hover_text("Richtung, Einrasten und einzelne Schritte");
                    kit::panel(&b, "einrasten", |ui| self.move_menu(ui, docs));
                });
            });
        });
        kit::group(ui, "Auswerten", |ui| self.tools_ribbon(ui))
    }

    /// Alles, was zum Verschieben gehört
    pub(super) fn move_menu(&mut self, ui: &mut Ui, docs: &[&Document]) {
        ui.set_width(310.0);
        ui.label(RichText::new("Richtung").font(kit::bold(13.0)));
        let ways = [(Lock::Free, "Frei", "In X und Y"), (Lock::X, "Nur X", "Y bleibt, wie es ist"), (Lock::Y, "Nur Y", "X bleibt, wie es ist")];
        kit::choice(ui, &mut self.lock, &ways);
        ui.add_space(4.0);
        let items = [
            ("Schritt zurück", "Nimmt nur die letzte Verschiebung zurück", self.can_take_back()),
            ("Schritt vor", "Stellt eine zurückgenommene Verschiebung wieder her", self.can_redo_move()),
        ];
        match kit::buttons(ui, &items) {
            Some(0) => self.undo_move(),
            Some(_) => self.redo_move(docs),
            None => {}
        }
        ui.add_space(2.0);
        ui.separator();
        self.snap.ui(ui);
    }

    /// Hinweis über dem Diagramm, wenn Kurven verschiedene X-Achsen benutzen.
    pub fn needs_notice(&self) -> bool {
        self.mixed_x()
    }

    pub fn notice(&mut self, ui: &mut Ui, docs: &[&Document]) {
        kit::row(ui, |ui| {
            kit::warn(ui, "⚠ Die Kurven haben verschiedene X-Achsen und liegen deshalb nicht vergleichbar übereinander.");
            if ui.button("Angleichen").on_hover_text("Alle Dateien auf die X-Achse der gewählten Kurve umstellen").clicked() {
                self.equalise_x(docs);
            }
        });
    }

    /// Wie viele Messpunkte im Ausschnitt liegen und wie sie gezeichnet sind.
    pub fn strip(&mut self, ui: &mut Ui) {
        if self.picking() {
            self.pick_strip(ui);
            return;
        }
        if self.marks.is_some() {
            self.mark_strip(ui);
            return;
        }
        let [all, seen, drawn] = self.counts;
        let n = crate::ui::app::thousands;
        kit::row(ui, |ui| {
            if self.series.is_empty() {
                ui.label("Keine Kurve gewählt");
                return;
            }
            let loading = self.series.iter().any(|s| self.visible(s) && s.unsettled(self.form));
            if self.paused && loading {
                kit::warn(ui, "Abgebrochen. Das Diagramm ist nicht vollständig.");
                if ui.button("Fortsetzen").clicked() {
                    self.paused = false;
                }
                return;
            }
            let green = Color32::from_rgb(0x2e, 0x9e, 0x5b);
            let blue = kit::of(ui).accent;
            let (color, text) = match self.form {
                _ if loading => (ui.visuals().warn_fg_color, "Messpunkte werden geladen …".to_owned()),
                Form::Histogram => (green, format!("Vollständig: alle {} Messpunkte gezählt", n(all))),
                Form::Spectrum => (green, "Spektrum aus allen Messpunkten".to_owned()),
                _ if drawn >= seen => (green, format!("Vollständig: alle {} Messpunkte im Ausschnitt gezeichnet", n(seen))),
                Form::Bar => (blue, format!("Alle {} Messpunkte geladen, je Balken der Mittelwert aus {}", n(seen), n((seen / drawn.max(1)).max(2)))),
                _ => (blue, format!("Alle {} Messpunkte geladen, auf {} verdichtet. Höchst- und Tiefstwerte bleiben sichtbar", n(seen), n(drawn))),
            };
            let (dot, _) = ui.allocate_exact_size(vec2(12.0, 12.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.center(), 4.5, color);
            ui.label(text);
            if !loading && all > seen && !matches!(self.form, Form::Histogram | Form::Spectrum) {
                ui.label(RichText::new(format!("({} außerhalb des Ausschnitts)", n(all - seen))).weak());
            }
        });
    }

    pub fn side_panel(&mut self, ui: &mut Ui, docs: &[&Document], dark: bool) -> Option<Request> {
        let mut req = None;
        if self.series.is_empty() {
            kit::section(ui, "kurven", "Kurven", true, |ui| kit::note(ui, "Wähle links Spalten aus, um sie zu zeichnen."));
            return None;
        }
        let mut remove = None;
        let many_docs = self.many_docs();
        let slots: Vec<usize> = self.series.iter().map(|s| self.slot(s)).collect();
        let twins: Vec<bool> = self.series.iter().map(|s| self.series.iter().any(|o| o.id != s.id && o.key == s.key)).collect();
        // Gleiche Spalten verschiedener Dateien stehen beisammen.
        let mut order: Vec<usize> = (0..self.series.len()).collect();
        if many_docs {
            order.sort_by_key(|&i| self.series.iter().position(|s| s.key == self.series[i].key));
        }
        let title = format!("Kurven ({})", self.series.len());
        let max = ui.available_height() * 0.38;
        kit::section(ui, "kurven", title, true, |ui| {
            egui::ScrollArea::vertical().id_salt("kurvenliste").max_height(max).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let mut head = None;
                for i in order {
                    if many_docs && head.as_ref() != Some(&self.series[i].key) {
                        head = Some(self.series[i].key.clone());
                        kit::row(ui, |ui| ui.add(egui::Label::new(RichText::new(&self.series[i].name).font(kit::bold(12.5))).truncate()));
                    }
                    let s = &mut self.series[i];
                    let file = docs.iter().find(|d| d.id == s.doc).map_or("", |d| d.name.as_str());
                    let label = if many_docs { file } else { &s.name };
                    kit::row(ui, |ui| {
                        kit::swatch(ui, colors::series(slots[i], dark));
                        let eye = if s.visible { icons::EYE } else { icons::EYE_OFF };
                        if kit::icon(ui, eye, false).on_hover_text("Kurve ein- oder ausblenden").clicked() {
                            s.visible = !s.visible;
                            self.adapt |= s.visible;
                        }
                        let busy = s.job.is_some() || (s.curve.is_none() && !self.paused);
                        let room = 28.0 + if busy { 22.0 } else { 0.0 } + if s.fitted.is_some() { 28.0 } else { 0.0 };
                        if kit::entry(ui, label, self.selected == Some(s.id), room).clicked() {
                            self.selected = Some(s.id);
                        }
                        if let Some(f) = &s.fitted {
                            let hint = format!("Best-Fit auf {}. Ein Klick zeigt ihn unter „Vorverarbeitung“, dort lässt er sich löschen.", f.to);
                            if kit::icon(ui, icons::BEST_FIT, false).on_hover_text(hint).clicked() {
                                self.selected = Some(s.id);
                            }
                        }
                        if busy {
                            ui.add(egui::Spinner::new().size(14.0));
                        }
                        if kit::icon(ui, icons::CLOSE, false).on_hover_text("Entfernen").clicked() {
                            remove = Some(s.id);
                        }
                    });
                }
            });
            if slots.iter().any(|s| *s > 7) {
                kit::note(ui, "Ab 9 Kurven wiederholen sich Farben.");
            }
            if !self.series.iter().any(|s| Some(s.id) == self.selected) {
                kit::note(ui, "Klicke eine Kurve an, um sie zu bearbeiten.");
            }
        });
        if let Some(id) = remove {
            self.series.retain(|s| s.id != id);
        }
        if self.tool() == Some(Tool::Measure) {
            egui::ScrollArea::vertical().id_salt("messwerte").auto_shrink(false).show(ui, |ui| self.measure_ui(ui, dark));
            return None;
        }
        if self.cursors.is_some() && self.can_pick() {
            let label = |s: &Series| match docs.iter().find(|d| d.id == s.doc) {
                Some(d) if many_docs => format!("{} · {}", s.name, d.name),
                _ => s.name.clone(),
            };
            ui.label(RichText::new("Werte an den Cursorn").font(kit::bold(13.0)));
            egui::ScrollArea::vertical().id_salt("cursorwerte").auto_shrink(false).show(ui, |ui| self.cursor_panel(ui, &label, dark));
            return None;
        }
        let i = self.series.iter().position(|s| Some(s.id) == self.selected)?;

        let before = (self.series[i].steps.clone(), self.series[i].rate);
        egui::ScrollArea::vertical().id_salt("eigenschaften").auto_shrink(false).show(ui, |ui| {
            let others: Vec<(u64, String)> = self
                .series
                .iter()
                .filter(|o| o.id != self.series[i].id)
                .map(|o| {
                    (
                        o.id,
                        if many_docs {
                            docs.iter().find(|d| d.id == o.doc).map_or(o.name.clone(), |d| format!("{} · {}", o.name, d.name))
                        } else {
                            o.name.clone()
                        },
                    )
                })
                .collect();
            let shared = self.targets(self.series[i].doc).len();
            if self.form == Form::Spectrum {
                self.spectrum_ui(ui, i);
            }
            let active = self.picking.as_ref().map(|p| p.step);
            let mut pick = Picker { active, time: self.series[i].x_kind.is_time(), can: self.can_pick() && self.best.is_none() };
            let fits = self.series.iter().filter(|s| s.fitted.is_some()).count();
            let calm = self.best.is_none();
            let mut unfit = None;
            kit::section(ui, "vorverarbeitung", "Vorverarbeitung", true, |ui| {
                let s = &mut self.series[i];
                if twins[i] {
                    kit::note(
                        ui,
                        if shared > 1 {
                            format!("Gilt für diese Spalte in {shared} angehakten Dateien.")
                        } else {
                            "Gilt nur für diese Datei.".into()
                        },
                    );
                }
                let (fitted, y_unit) = (s.fitted.clone(), s.unit.clone());
                let x_unit = if s.x_kind.is_time() { "s" } else { "" };
                let tail = |ui: &mut Ui| {
                    if let Some(f) = &fitted {
                        unfit = ui.add_enabled_ui(calm, |ui| f.card(ui, fits, x_unit, &y_unit)).inner;
                    }
                };
                if steps_ui(ui, &mut s.steps, s.auto_rate, Some(&mut pick), tail) {
                    s.stale = true;
                }
                if s.steps.iter().any(Step::needs_rate) && self.form != Form::Spectrum {
                    kit::prop(ui, "Abtastrate", "Werte je X-Einheit, bei Zeitachsen in Hz", |ui| {
                        let mut auto = s.rate.is_none();
                        if kit::check(ui, &mut auto, "aus X", "Berechnet die Abtastrate aus den Abständen der X-Werte. Ausschalten, um sie selbst einzutragen.").changed() {
                            s.rate = if auto { None } else { Some(s.auto_rate.unwrap_or(1000.0)) };
                            s.stale = true;
                        }
                        match &mut s.rate {
                            Some(r) => s.stale |= kit::wide(ui, crate::ui::num(r).speed(1.0).range(1e-9..=1e12).suffix(" Hz")).changed(),
                            None => {
                                ui.label(s.auto_rate.map_or("unbekannt".into(), fmt_num));
                            }
                        }
                    });
                    if s.x == Axis::Row {
                        kit::note(ui, "X ist die Zeilennummer: Frequenzen gelten je Zeile, sofern du keine Abtastrate angibst.");
                    }
                }
                if let Some(e) = &s.error {
                    kit::error(ui, e);
                }
                let (id, steps) = (s.id, s.steps.clone());
                if !steps.is_empty() && !others.is_empty() && kit::buttons(ui, &[("Auf alle Kurven anwenden", "", true)]).is_some() {
                    for o in self.series.iter_mut().filter(|o| o.id != id) {
                        o.steps = for_others(&steps);
                        o.stale = true;
                    }
                }
                let s = &self.series[i];
                if let Some(c) = &s.curve {
                    let can = (!s.steps.is_empty() || s.place()[1..] != [0.0, 1.0, 0.0]) && s.error.is_none() && s.hold.is_none();
                    let hint = "Schreibt das Ergebnis samt Verschiebung in Y, Faktor und Neigung in die Tabelle. Die Verschiebung in X bleibt eine reine Anzeigeoption.";
                    if kit::buttons(ui, &[("Als neue Spalte übernehmen", hint, can)]).is_some() {
                        req = Some(Request::AddColumn {
                            doc: s.doc,
                            name: format!("{} (bearbeitet)", s.name),
                            unit: s.unit.clone(),
                            vals: c.y.iter().map(|v| v + s.dy).collect(),
                            note: format!("aus „{}“{}", s.name, s.work()),
                        });
                    }
                }
            });
            match unfit {
                Some(bestfit::Drop::One) => self.drop_fit(Some(self.series[i].id)),
                Some(bestfit::Drop::All) => self.drop_fit(None),
                None => {}
            }
            if pick.active != active {
                self.picking = pick.active.map(|k| Picking::new(self.series[i].id, k));
                self.marks = None;
                self.paused = false;
            }
            kit::section(ui, "lage", "Verschiebung", false, |ui| {
                if self.best.is_some() {
                    kit::note(ui, "Solange das Best-Fit-Fenster offen ist, bestimmt es die Lage.");
                    return;
                }
                let s = &mut self.series[i];
                let was = s.place();
                let (wx, wy) = s.curve.as_ref().and_then(|c| c.bounds).map_or((1.0, 1.0), |b| (b[1] - b[0], b[3] - b[2]));
                let first = |v: &Col| -v.iter().copied().find(|v| v.is_finite()).unwrap_or(0.0);
                let start = s.curve.as_ref().map(|c| [first(&c.x), first(&c.y)]);
                for (k, (n, v, w)) in [("in X", &mut s.dx, wx), ("in Y", &mut s.dy, wy)].into_iter().enumerate() {
                    kit::prop_w(ui, 40.0, n, "", |ui| {
                        let room = vec2(ui.available_width() - 112.0, kit::ROW - 2.0);
                        ui.add_sized(room, crate::ui::num(v).speed((w / 1000.0).max(1e-9)).max_decimals(6));
                        if let Some(a) = start {
                            let b = egui::Button::new(RichText::new("Anfang auf 0").size(12.0));
                            if ui.add_sized(vec2(78.0, kit::ROW - 2.0), b).clicked() {
                                *v = a[k];
                            }
                        }
                        if kit::icon(ui, icons::RESET, false).on_hover_text("Verschiebung aufheben").clicked() {
                            *v = 0.0;
                        }
                    });
                }
                let more = [
                    ("Faktor", "Streckt die Werte, bevor sie verschoben werden", 1.0, 2, 0.001),
                    ("Neigung", "Zuschlag je X-Einheit, gerechnet ab dem ersten X", 0.0, 3, wy / wx.max(1e-300) / 1000.0),
                ];
                for (n, hint, none, k, step) in more {
                    let mut p = s.place();
                    kit::prop_w(ui, 60.0, n, hint, |ui| {
                        let room = vec2(ui.available_width() - 28.0, kit::ROW - 2.0);
                        ui.add_sized(room, crate::ui::num(&mut p[k]).speed(step.max(1e-12)).max_decimals(9));
                        if kit::icon(ui, icons::RESET, false).on_hover_text("Zurücksetzen").clicked() {
                            p[k] = none;
                        }
                    });
                    s.set_place(p);
                }
                // Ein zurückgesetzter Wert enthält auch keinen Best-Fit mehr.
                let now = s.place();
                if let Some(f) = &mut s.fitted {
                    (0..4).filter(|&k| now[k] != was[k] && now[k] == bestfit::NEUTRAL[k]).for_each(|k| f.by[k] = bestfit::NEUTRAL[k]);
                }
                let own = [self.x_key(&self.series[i]), self.y_key(&self.series[i])].map(|k| k.is_some());
                if own != [false; 2] {
                    let what = if own == [true; 2] { "Achsen" } else if own[0] { "X-Achse" } else { "Y-Achse" };
                    kit::note(ui, format!("Die Kurve hat eigene {what}. Ziehen im Diagramm versetzt dort nur die Achse, nicht die Werte hier."));
                }
                let items = [
                    ("Best-Fit …", "Findet die Lage, in der sich beliebig viele Kurven am besten decken.", self.fittable()),
                    ("Alle zurücksetzen", "Legt alle Kurven und Achsen wieder an ihren Platz. Lässt sich rückgängig machen.", self.displaced()),
                ];
                match kit::buttons(ui, &items) {
                    Some(0) => self.open_fit(),
                    Some(_) => self.reset_moves(),
                    None => {}
                }
            });
            let s = &self.series[i];
            if let Some(c) = &s.curve {
                kit::section(ui, "kennwerte", "Kennwerte", true, |ui| {
                    let (mut n, mut mean, mut m2) = (0.0, 0.0, 0.0);
                    let key = Id::unique(("kennwerte", Arc::as_ptr(c) as usize));
                    let stats: [f64; 3] = ui.data(|d| d.get_temp(key)).unwrap_or_else(|| {
                        for v in c.y.iter().filter(|v| v.is_finite()) {
                            n += 1.0;
                            let d = v - mean;
                            mean += d / n;
                            m2 += d * (v - mean);
                        }
                        [n, mean, (m2 / (n - 1.0).max(1.0)).sqrt()]
                    });
                    ui.data_mut(|d| d.insert_temp(key, stats));
                    if let Some(b) = c.bounds {
                        kit::value(ui, "Anzahl", &crate::ui::app::thousands(stats[0] as u64));
                        for (k, v) in [
                            ("Minimum", b[2] + s.dy),
                            ("Maximum", b[3] + s.dy),
                            ("Spanne", b[3] - b[2]),
                            ("Mittelwert", stats[1] + s.dy),
                            ("Standardabweichung", stats[2]),
                        ] {
                            kit::value(ui, k, &fmt_num(v));
                        }
                    } else {
                        kit::note(ui, "Die Spalte enthält keine Zahlen.");
                    }
                });
            }
        });
        if before != (self.series[i].steps.clone(), self.series[i].rate) {
            self.propagate(i);
        }
        req
    }
}
