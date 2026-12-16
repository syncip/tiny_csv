//! Tests der ganzen Anwendung ohne Fenster

use super::*;

/// Die ganze Anwendung ohne Fenster
struct Run {
    app: App,
    ctx: Context,
    frame: eframe::Frame,
    time: f64,
    texts: Vec<(String, egui::Rect)>,
    shapes: Vec<String>,
}

impl Run {
    fn new(files: &[PathBuf]) -> Self {
        let mut app = App::with(Settings::default(), None);
        files.iter().for_each(|f| app.open_path(f));
        let ctx = Context::default();
        kit::style(&ctx);
        let mut r = Self { app, ctx, frame: eframe::Frame::_new_kittest(), time: 0.0, texts: vec![], shapes: vec![] };
        let n = files.len();
        r.until(|a| a.open.len() == n && a.open.iter().all(|o| o.doc.ready() && !o.fresh));
        // Geöffnet wird parallel; die Reihenfolge der Reiter hinge sonst vom Zufall ab.
        r.app.open.sort_by_key(|o| files.iter().position(|f| std::path::absolute(f).ok().as_ref() == Some(&o.doc.path)));
        r
    }

    fn draw(&mut self, events: Vec<egui::Event>) {
        self.time += 0.05;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
            time: Some(self.time),
            focused: true,
            events,
            ..Default::default()
        };
        let Self { app, ctx, frame, .. } = self;
        let mut out = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, frame));
        out.textures_delta.clear();
        let above = |s: &&egui::epaint::ClippedShape| s.shape.visual_bounding_rect().max.y < 770.0;
        self.shapes = out.shapes.iter().filter(above).map(|s| format!("{:?}", s.shape)).collect();
        self.texts = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.visual_bounding_rect().intersect(s.clip_rect))),
                _ => None,
            })
            .collect();
    }

    fn until(&mut self, done: impl Fn(&App) -> bool) {
        for _ in 0..600 {
            self.draw(vec![]);
            if done(&self.app) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("wird nicht fertig");
    }

    /// Klickt auf eine sichtbare Beschriftung.
    fn press(&mut self, text: &str) {
        for _ in 0..3 {
            self.draw(vec![]);
        }
        self.press_seen(text);
    }

    fn press_seen(&mut self, text: &str) {
        let hit = self.texts.iter().rev().find(|t| t.0 == text && t.1.is_positive());
        let pos = hit.unwrap_or_else(|| panic!("„{text}“ ist nicht zu sehen")).1.center();
        self.draw(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            let button = egui::PointerButton::Primary;
            self.draw(vec![egui::Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }]);
        }
        self.draw(vec![]);
    }

    /// Alles Gezeichnete über der Statusleiste, ohne Maus darüber
    fn picture(&mut self) -> Vec<String> {
        self.draw(vec![egui::Event::PointerMoved(egui::pos2(640.0, 790.0))]);
        self.until(|a| !a.chart.busy() && !a.open.iter().any(|o| o.surface.as_ref().is_some_and(|s| s.progress().is_some())));
        // Einblendungen sind nach einer Sekunde fertig.
        (0..20).for_each(|_| self.draw(vec![]));
        self.shapes.clone()
    }

    /// Drückt auf eine Beschriftung und verlangt, dass danach etwas anders aussieht.
    fn works(&mut self, text: &str) {
        let before = self.picture();
        self.press_seen(text);
        assert!(self.picture() != before, "„{text}“ ändert nichts");
    }

    /// Öffnet ein Menü des Menübands und wählt einen Eintrag.
    fn pick(&mut self, menu: &str, item: &str) {
        let before = self.picture();
        self.press_seen(menu);
        self.press(item);
        self.press_key(egui::Key::Escape);
        assert!(self.picture() != before, "„{menu}“ → „{item}“ ändert nichts");
    }

    fn press_key(&mut self, key: egui::Key) {
        let modifiers = Modifiers::NONE;
        self.draw(vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
        self.draw(vec![]);
    }

    fn cell(&self, i: usize, r: u64, c: usize) -> String {
        self.app.open[i].doc.view.cell(r, c)
    }
}

fn two_files() -> (tempfile::TempDir, Vec<PathBuf>) {
    let t = tempfile::tempdir().unwrap();
    let files = [10, 20].map(|k| {
        let p = t.path().join(format!("v{k}.csv"));
        let text = (0..50).fold(String::from("Zeit;Kraft\n"), |s, i| s + &format!("{i};{}\n", i * k));
        std::fs::write(&p, text).unwrap();
        p
    });
    (t, files.to_vec())
}

/// Ein Sensor mit 100 Hz und Zeit, eine Prüfmaschine mit 40 Hz ohne Zeit, 5 s später gestartet
fn sensor_and_machine() -> (tempfile::TempDir, Vec<PathBuf>) {
    let t = tempfile::tempdir().unwrap();
    let load = |t: f64| ((t - 10.0) / 30.0).clamp(0.0, 1.0).powf(1.5) - ((t - 50.0) / 12.0).clamp(0.0, 1.0);
    let sensor = (0..8000).fold(String::from("Zeit;Dehnung\ns;\n"), |s, i| {
        let t = f64::from(i) / 100.0;
        s + &format!("{t:.2};{:.5}\n", 7.0 - 3.0 * load(t)).replace('.', ",")
    });
    let machine = (0..2600).fold(String::from("Last (N);Weg (mm)\n"), |s, i| {
        let t = f64::from(i) / 40.0 + 5.0;
        s + &format!("{:.4};{:.4}\n", 400.0 * load(t), t * 0.1).replace('.', ",")
    });
    let files = [("sensor.csv", sensor), ("maschine.csv", machine)].map(|(n, text)| {
        let p = t.path().join(n);
        std::fs::write(&p, text).unwrap();
        p
    });
    (t, files.to_vec())
}

#[test]
fn dateien_verknuepfen() {
    let (_t, files) = sensor_and_machine();
    let mut r = Run::new(&files);
    let at = |r: &Run, n: &str| r.app.open.iter().position(|o| o.doc.name == n).unwrap();
    let (s, m) = (at(&r, "sensor.csv"), at(&r, "maschine.csv"));
    let (sensor, machine) = (r.app.open[s].doc.id, r.app.open[m].doc.id);
    // Auch von der Maschine aus ist die Datei mit Zeit das Ziel.
    r.app.active = machine;
    r.app.mode = Mode::Table;
    r.press("Dateien\nverknüpfen");
    assert_eq!(r.app.link.as_ref().map(|l| (l.target, l.source)), Some((sensor, machine)));
    r.until(|a| a.link.as_ref().is_some_and(|l| l.hit.is_some() && !l.busy()));
    let l = r.app.link.as_ref().unwrap();
    assert!((1.0 / l.map.step - 40.0).abs() < 0.02 && (l.map.start - 5.0).abs() < 0.03, "{:?}", l.map);
    assert!(l.hit.unwrap().r < -0.999);
    let found = l.map;
    // Jede Art der Zuordnung, dann zurück
    r.press("Gleiche Dauer");
    r.press("Ähnliches Signal");
    r.until(|a| a.link.as_ref().is_some_and(|l| !l.busy()));
    assert_eq!(r.app.link.as_ref().unwrap().map, found);
    r.press("Extrapolieren");
    r.press("Übernehmen");
    r.until(|a| a.link.is_none());
    r.until(|a| !a.chart.busy());
    let d = &r.app.open[s].doc;
    assert_eq!((d.view.n_cols(), d.view.col_name(2), d.view.col_unit(2)), (4, "Last".into(), "N".into()));
    assert_eq!((d.view.col_name(3), d.view.col_unit(3)), ("Weg".into(), "mm".into()));
    // Der Weg folgt der Zeit des Sensors, über die Maschine hinaus verlängert.
    for row in [2, 1002, 4002, 7902] {
        let v = d.view.cell_number(row, 3).unwrap();
        assert!((v - (row - 2) as f64 / 1000.0).abs() < 0.02, "{row}: {v}");
    }
    let docs: Vec<&Document> = r.app.open.iter().map(|o| &o.doc).collect();
    assert!(r.app.mode == Mode::Chart && r.app.chart.x_of(&docs, d) == Axis::Col(d.view.col_src(3)) && r.app.chart.has(sensor, d.view.col_src(1)));
    assert!(!(0..2).any(|c| r.app.chart.has(machine, ColSrc::Orig(c))));
    // Noch einmal ersetzt die Spalten, und ein Schritt nimmt beide zurück.
    r.press("Aus anderer Datei …");
    r.until(|a| a.link.as_ref().is_some_and(|l| l.hit.is_some() && !l.busy()));
    r.press("Gleiche Dauer");
    r.press("Übernehmen");
    r.until(|a| a.link.is_none());
    let d = &mut r.app.open[s].doc;
    assert_eq!(d.view.n_cols(), 4);
    d.undo();
    d.undo();
    assert_eq!(d.view.n_cols(), 2);
    r.until(|a| !a.chart.busy());
}

/// Zwei Belastungen eines Sensors: Kraft auf und ab, Signal mit Hysterese
fn loads() -> (tempfile::TempDir, Run) {
    let t = tempfile::tempdir().unwrap();
    let files = [0.0, 0.5].map(|off| {
        let p = t.path().join(format!("lauf{off}.csv"));
        let text = (0..=1000).fold(String::from("Kraft [N];Signal [mV]\n"), |s, i| {
            let x = f64::from(if i <= 500 { i } else { 1000 - i }) / 5.0;
            let back = if i > 500 { 4.0 * (1.0 - ((x - 50.0) / 50.0).powi(2)) } else { 0.0 };
            s + &format!("{x};{}\n", 10.0 + 2.0 * x + back + off).replace('.', ",")
        });
        std::fs::write(&p, text).unwrap();
        p
    });
    let mut r = Run::new(&files);
    let App { chart, open, .. } = &mut r.app;
    let docs: Vec<&Document> = open.iter().map(|o| &o.doc).collect();
    for d in &docs {
        chart.set_x(&docs, d.id, Axis::Col(ColSrc::Orig(0)));
        if !chart.has(d.id, ColSrc::Orig(1)) {
            chart.toggle(&docs, d.id, 1);
        }
    }
    r.app.mode = Mode::Chart;
    r.until(|a| !a.chart.busy());
    (t, r)
}

#[test]
fn kennlinie_und_mittelkurve() {
    let (_t, mut r) = loads();
    r.press("Mittel, Kennlinie");
    r.until(|a| a.trials.as_ref().is_some_and(|t| !t.busy()));
    r.press("Kennlinie");
    r.until(|a| a.trials.as_ref().is_some_and(|t| t.line().is_some()));
    let c = r.app.trials.as_ref().unwrap().line().unwrap().clone();
    assert!(c.mean.curves == 2 && (c.slope - 2.0).abs() < 0.02 && (c.hysteresis.unwrap() - 2.0).abs() < 0.1, "{c:?}");
    // Die Umrechnung kommt als Formel in die Tabelle und trifft die Kraft.
    r.press("Umgerechnete Spalte anlegen");
    assert!(r.app.mode == Mode::Table && r.app.trials.is_none());
    let i = r.app.pos(r.app.active).unwrap();
    r.until(|a| !a.open[i].doc.calc_pending() && a.open[i].calc.is_none());
    let v = &r.app.open[i].doc.view;
    assert_eq!((v.n_cols(), v.col_name(2)), (3, "Kraft aus Signal [N]".into()), "{}", v.col_name(2));
    for row in [1, 251, 501, 900] {
        let (x, y) = (v.cell_number(row, 0).unwrap(), v.cell_number(row, 2).unwrap());
        assert!((x - y).abs() < 2.5, "{row}: {x} {y}");
    }
    // Die Mittelkurve wird eine eigene, ungespeicherte Tabelle.
    r.app.mode = Mode::Chart;
    r.until(|a| !a.chart.busy());
    r.press("Mittel, Kennlinie");
    r.until(|a| a.trials.as_ref().is_some_and(|t| !t.busy()));
    r.press("Mittelkurve als Tabelle öffnen");
    r.until(|a| a.open.iter().all(|o| o.doc.ready()));
    let d = &r.app.open[2].doc;
    assert!(r.app.open.len() == 3 && d.dirty() && d.made());
    assert_eq!((d.view.n_data_rows(), d.view.n_cols(), d.view.col_name(5)), (500, 9, "Signal Rückweg [mV]".into()));
    assert!((d.view.cell_number(250, 1).unwrap() - 110.0).abs() < 0.8, "{}", d.view.cell(250, 1));
}

#[test]
fn daten_pruefen_und_protokoll() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("sensor.csv");
    let text = (0..2000).filter(|i| !(700..720).contains(i)).fold(String::from("Zeit [s];Gut;Haengt\n"), |s, i| {
        let y = (f64::from(i) * 0.01).sin();
        let h = if (1000..1300).contains(&i) { 0.5 } else { y };
        s + &format!("{};{y};{h}\n", f64::from(i) / 100.0).replace('.', ",")
    });
    std::fs::write(&p, text).unwrap();
    let mut r = Run::new(&[p]);
    r.app.mode = Mode::Table;
    r.press("Daten\nprüfen");
    r.until(|a| a.inspect.as_ref().is_some_and(|w| w.result().is_some()));
    assert_eq!(r.app.inspect.as_ref().unwrap().result(), Some((3, 1, 1)));
    r.press("Zeigen");
    assert!(r.app.inspect.is_none() && r.app.open[0].table.cursor == (700, 0), "{:?}", r.app.open[0].table.cursor);
    r.press("Daten\nprüfen");
    r.until(|a| a.inspect.as_ref().is_some_and(|w| w.result().is_some()));
    r.press("Befund als Tabelle öffnen");
    r.until(|a| a.open.len() == 2 && a.open[1].doc.ready());
    assert_eq!((r.app.open[1].doc.view.n_data_rows(), r.cell(1, 3, 0)), (3, "Haengt".into()));
    // Das Protokoll nennt Prüfsumme und jeden Schritt.
    r.app.open[0].doc.add_formula_col(3, "Doppelt", "", "[Gut] * 2").unwrap();
    r.app.report = Some(Report::new());
    r.draw(vec![]);
    r.until(|a| a.report.as_ref().is_some_and(|w| !w.busy()));
    let docs: Vec<&Document> = r.app.open.iter().map(|o| &o.doc).collect();
    let text = r.app.report.as_ref().unwrap().text(&docs, &r.app.chart.describe(&docs));
    let sum = text.lines().find_map(|l| l.strip_prefix("- SHA-256: ")).unwrap();
    assert!(sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()), "{sum}");
    assert!(text.contains("Spalte D „Doppelt“: Formel") && text.contains("Ergebnis einer Auswertung"), "{text}");
}

/// Eine Datei, die zu einer laufenden Auswertung dazukommt, wird gelesen, berechnet und gezeichnet wie die anderen.
#[test]
fn neue_datei_uebernimmt_alles() {
    let t = tempfile::tempdir().unwrap();
    let files: Vec<PathBuf> = (1..=4)
        .map(|k| {
            let p = t.path().join(format!("probe{k}.csv"));
            let text = (0..200).fold(String::from("Zeit;Kraft;Weg\n"), |s, i| s + &format!("{i};{};{}\n", i * k, i % 7));
            std::fs::write(&p, text).unwrap();
            p
        })
        .collect();
    let mut r = Run::new(&files[..3]);
    let ids: Vec<u64> = r.app.open.iter().map(|o| o.doc.id).collect();
    r.until(|a| a.open.iter().all(|o| !o.fresh));
    // Einheit für alle drei, wie aus dem Fenster „Einlesen“
    let read = ReadAs::units_only(ids.clone(), &r.app.open[0].doc.view.fmt, vec![("Kraft".into(), "kN".into())]);
    r.app.remember_read(&read);
    r.app.apply_read(&read);
    // Berechnete Spalte in allen dreien
    let mut f = FormulaDialog::new(&r.app.open[0].doc, 1, ids.clone(), false);
    (f.text, f.name, f.place) = ("[Kraft] * 2".into(), "Doppelt".into(), Place::End);
    assert_eq!(r.app.add_formula(&f), Ok(3));
    // Kraft in allen dreien gezeichnet, gemeinsam geglättet
    r.app.mode = Mode::Chart;
    {
        let App { chart, open, .. } = &mut r.app;
        let docs: Vec<&Document> = open.iter().map(|o| &o.doc).collect();
        chart.join(&docs, ids[0], ids[1]);
        chart.join(&docs, ids[0], ids[2]);
        chart.toggle(&docs, ids[0], 1);
        chart.series.iter_mut().for_each(|s| s.steps = vec![Step::MovingAvg(5)]);
    }
    r.until(|a| !a.chart.busy() && a.open.iter().all(|o| !o.doc.calc_pending()));
    assert_eq!(r.app.chart.series.len(), 3);
    r.app.open_path(&files[3]);
    r.until(|a| a.open.len() == 4 && a.open.iter().all(|o| !o.fresh && o.doc.ready()) && !a.chart.busy());
    let o = &r.app.open[3];
    let v = &o.doc.view;
    let names: Vec<String> = (0..v.n_cols()).map(|c| v.col_name(c)).collect();
    assert_eq!(names, ["Zeit", "Kraft", "Weg", "Doppelt"]);
    assert_eq!(v.col_unit(1), "kN");
    let mine: Vec<_> = r.app.chart.series.iter().filter(|s| s.doc == o.doc.id).collect();
    assert!(mine.len() == 1 && mine[0].name == "Kraft" && mine[0].steps == vec![Step::MovingAvg(5)], "{}", mine.len());
    assert!(r.app.chart.targets(ids[0]).contains(&o.doc.id));
    r.until(|a| a.open[3].calc.is_none() && !a.open[3].doc.calc_pending());
    assert_eq!(r.app.open[3].doc.view.cell_number(5, 3), Some(32.0));
}

/// Eine gespeicherte Auswertung stellt Einheiten, berechnete und gefilterte Spalten und das Diagramm wieder her.
#[test]
fn auswertung_speichern_und_oeffnen() {
    let (t, files) = two_files();
    let mut r = Run::new(&files);
    let ids: Vec<u64> = r.app.open.iter().map(|o| o.doc.id).collect();
    let read = ReadAs::units_only(ids.clone(), &r.app.open[0].doc.view.fmt, vec![("Kraft".into(), "kN".into())]);
    r.app.remember_read(&read);
    r.app.apply_read(&read);
    let mut f = FormulaDialog::new(&r.app.open[0].doc, 1, ids.clone(), false);
    (f.text, f.name, f.place) = ("[Kraft] * 2".into(), "Doppelt".into(), Place::End);
    assert_eq!(r.app.add_formula(&f), Ok(2));
    let g = FilterDialog { doc: ids[0], col: 1, steps: vec![Step::MovingAvg(3)], rate: None, place: Place::Beside, files: HashSet::from([ids[0]]), error: None };
    r.app.run_filter(&g);
    r.until(|a| a.computing.is_empty() && a.open.iter().all(|o| !o.doc.calc_pending() && o.calc.is_none()));
    r.app.mode = Mode::Chart;
    {
        let App { chart, open, .. } = &mut r.app;
        let docs: Vec<&Document> = open.iter().map(|o| &o.doc).collect();
        chart.join(&docs, ids[0], ids[1]);
        chart.toggle(&docs, ids[0], 1);
        chart.series.iter_mut().for_each(|s| s.steps = vec![Step::MovingAvg(5)]);
        chart.series[0].dx = 2.5;
    }
    r.until(|a| !a.chart.busy());
    assert!(r.app.open.iter().all(|o| r.app.loose(&o.doc).is_empty()));
    let names = |a: &App, i: usize| (0..a.open[i].doc.view.n_cols()).map(|c| a.open[i].doc.view.col_name(c)).collect::<Vec<_>>();
    let before = [names(&r.app, 0), names(&r.app, 1)];
    assert_eq!(before[0], ["Zeit", "Kraft", "Kraft (gefiltert)", "Doppelt"]);
    let p = t.path().join("versuch.tinycsv");
    r.app.write_evaluation(&p).unwrap();

    // Eine andere Sitzung mit einer fremden Datei, die vorher geschlossen wird
    let other = t.path().join("fremd.csv");
    std::fs::write(&other, "A;B\n1;2\n").unwrap();
    let mut r = Run::new(std::slice::from_ref(&other));
    r.app.open_path(&p);
    r.until(|a| a.restore.is_none() && a.pending_eval.is_none() && a.computing.is_empty() && !a.chart.busy() && a.open.iter().all(|o| o.doc.ready() && !o.doc.calc_pending() && o.calc.is_none()));
    assert_eq!(r.app.open.len(), 2, "{:?}", r.app.toast);
    assert!(!r.app.toast.as_ref().is_some_and(|t| t.1), "{:?}", r.app.toast);
    r.app.open.sort_by_key(|o| files.iter().position(|f| *f == o.doc.path));
    assert_eq!([names(&r.app, 0), names(&r.app, 1)], before);
    assert_eq!(r.app.open[1].doc.view.col_unit(1), "kN");
    assert_eq!(r.app.open[0].doc.view.cell_number(5, 3), Some(80.0));
    assert!(r.app.mode == Mode::Chart);
    let s = &r.app.chart.series;
    assert_eq!(s.len(), 2);
    assert!(s.iter().all(|s| s.name == "Kraft" && s.steps == vec![Step::MovingAvg(5)]));
    let first = s.iter().find(|s| s.doc == r.app.open[0].doc.id).unwrap();
    assert_eq!(first.dx, 2.5);
    let ids: Vec<u64> = r.app.open.iter().map(|o| o.doc.id).collect();
    assert!(r.app.chart.targets(ids[0]).contains(&ids[1]));
    // Spalten der Auswertung zählen wieder als ihre eigenen, nicht als lose Änderungen.
    assert!(r.app.open.iter().all(|o| r.app.loose(&o.doc).is_empty()));
    // Eine geänderte Zelle dagegen kann die Auswertung nicht festhalten.
    r.app.open[1].doc.set_cells([(3, 1, "7".into())]);
    assert_eq!(r.app.loose(&r.app.open[1].doc), ["geänderte Zellen"]);
}

/// Auch lange Zeitangaben machen das Fenster nicht breiter als den Bildschirm.
#[test]
fn einlesen_passt_auf_den_bildschirm() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("zeit.csv");
    let text = (0..50).fold(String::from("Ein ziemlich langer Name für die Zeit;Wert\n"), |s, i| s + &format!("12.12.2026 08:00:{:02},000;{i}\n", i % 60));
    std::fs::write(&p, text).unwrap();
    let mut r = Run::new(&[p]);
    r.app.mode = Mode::Table;
    r.press("Einlesen");
    for _ in 0..8 {
        r.draw(vec![]);
    }
    r.picture();
    let b = r.texts.iter().rfind(|t| t.0 == "Anwenden").expect("Anwenden fehlt").1;
    let c = r.texts.iter().find(|t| t.0.starts_with("Trennzeichen")).expect("Trennzeichen fehlt").1;
    assert!(b.right() < 1280.0 && c.left() > 0.0, "{b:?} {c:?}");
}

/// Jedes Ankreuzfeld erklärt sich beim Überfahren, auch ein gesperrtes.
#[test]
fn ankreuzfelder_erklaeren_sich() {
    let (_t, mut r) = drawn();
    let hover = |r: &mut Run, text: &str, hint: &str| {
        (0..3).for_each(|_| r.draw(vec![]));
        let at = r.texts.iter().filter(|t| t.0 == text).min_by(|a, b| a.1.min.x.total_cmp(&b.1.min.x)).unwrap_or_else(|| panic!("„{text}“ fehlt")).1.center();
        (0..30).for_each(|k| r.draw(if k < 2 { vec![egui::Event::PointerMoved(at + egui::vec2(k as f32, 0.0))] } else { vec![] }));
        assert!(r.texts.iter().any(|t| t.0.contains(hint)), "„{text}“ ohne Erklärung");
    };
    hover(&mut r, "Kraft", "Zeichnet diese Spalte als Kurve");
    r.app.mode = Mode::Table;
    r.app.open_export();
    hover(&mut r, "Zeilen vor der Tabelle mitschreiben", "Angaben über der Tabelle");
    r.app.export.as_mut().unwrap().opts.enc = Enc::Cp1252;
    hover(&mut r, "Für Excel kennzeichnen (BOM)", "Nur bei UTF-8 nötig");
    // Kein Feld umgeht den Hinweis.
    for f in std::fs::read_dir("src/ui").unwrap().chain(std::fs::read_dir("src/ui/chart").unwrap()).chain(std::fs::read_dir("src/ui/surface").unwrap()) {
        let p = f.unwrap().path();
        if p.extension().is_some_and(|e| e == "rs") && !p.ends_with("kit.rs") {
            let text = std::fs::read_to_string(&p).unwrap();
            assert!(!text.contains(concat!("ui.check", "box(")) && !text.contains(concat!("Checkbox::", "new(")), "{p:?}");
        }
    }
}

/// Tauschen, andere Datei schließen und von Hand eintragen, ohne dass etwas hängen bleibt
#[test]
fn verknuepfen_tauschen_und_abbrechen() {
    let (_t, files) = sensor_and_machine();
    let mut r = Run::new(&files);
    r.app.mode = Mode::Table;
    r.press("Dateien\nverknüpfen");
    let (a, b) = r.app.link.as_ref().map(|l| (l.target, l.source)).unwrap();
    r.press("⇄  Ziel und Quelle tauschen");
    let l = r.app.link.as_ref().unwrap();
    assert!((l.target, l.source) == (b, a) && !l.search);
    r.until(|a| a.link.as_ref().is_some_and(|l| !l.busy()));
    r.press("Von Hand");
    r.app.close(a);
    (0..3).for_each(|_| r.draw(vec![]));
    assert!(r.app.link.is_none() && r.app.open.len() == 1);
}

/// Zeichnet die Spalte „Kraft“ beider Dateien.
fn drawn() -> (tempfile::TempDir, Run) {
    let (t, files) = two_files();
    let mut r = Run::new(&files);
    r.app.mode = Mode::Chart;
    let App { chart, open, .. } = &mut r.app;
    let docs: Vec<&Document> = open.iter().map(|o| &o.doc).collect();
    docs.iter().for_each(|d| drop(chart.toggle(&docs, d.id, 1)));
    r.until(|a| !a.chart.busy());
    (t, r)
}

/// Die Cursor lesen alle Kurven an beiden Stellen ab, auch zwischen den Messpunkten und nach dem Verschieben.
#[test]
fn cursor_lesen_ab() {
    let (_t, mut r) = drawn();
    r.app.chart.toggle_cursors();
    assert!(r.app.chart.cursors_on());
    r.app.chart.place_cursors(10.5, 30.0);
    (0..3).for_each(|_| r.draw(vec![]));
    assert!(r.texts.iter().any(|t| t.0 == "Werte an den Cursorn") && r.texts.iter().any(|t| t.0 == "Δ"), "keine Werte zu sehen");
    let v: Vec<_> = (0..2).map(|i| r.app.chart.cursor_values(i).unwrap()).collect();
    assert_eq!(v[0], [(10.5, Some(105.0)), (30.0, Some(300.0))]);
    assert_eq!(v[1], [(10.5, Some(210.0)), (30.0, Some(600.0))]);
    // Eine verschobene Kurve zeigt die Werte so, wie sie im Diagramm liegen.
    r.app.chart.series[0].dx = 5.0;
    r.until(|a| !a.chart.busy());
    (0..5).for_each(|_| r.draw(vec![]));
    assert_eq!(r.app.chart.cursor_values(0).unwrap()[1], (30.0, Some(250.0)));
    r.app.chart.toggle_cursors();
    assert!(!r.app.chart.cursors_on());
}

/// Jeder Befehl im Menüband des Diagramms bewirkt etwas.
#[test]
fn menueband_diagramm() {
    let (_t, mut r) = drawn();
    for t in ["Punkte", "Balken", "Histogramm", "Spektrum", "Linie", "Messpunkte", "Je Einheit", "Je Spalte", "Ein Bild"] {
        // Beide Kurven haben dieselbe Spalte und Einheit: Hier ändert sich nur der Schalter.
        r.works(t);
    }
    for (menu, item) in [("Achsen\n⏷", "Je Kurve"), ("Achsen\n⏷", "Je Datei"), ("Achsen\n⏷", "Je Einheit"), ("Optionen ⏷", "Nur X"), ("Optionen ⏷", "Frei")] {
        r.pick(menu, item);
    }
    for t in ["Ausschnitt", "Ausschnitt", "Tabelle", "Verschieben", "Verschieben", "Messen", "Punkte löschen"] {
        // „Tabelle“ heißt auch der Reiter; gemeint ist der Befehl, der zuletzt gezeichnet ist.
        r.works(t);
    }
    // So heißt auch der Bereich in der Seitenleiste; gemeint ist der Befehl.
    r.picture();
    r.texts.retain(|t| t.1.bottom() < 130.0);
    r.press_seen("Punkte löschen");
    assert!(r.app.chart.tool().is_none());
    // Das geteilte Fenster wieder schließen
    r.app.split = false;
    for t in ["Nullabgleich", "Nullabgleich", "Best-Fit …", "Abbrechen"] {
        r.works(t);
    }
    r.app.chart.series.iter_mut().for_each(|s| s.steps.clear());
    for (name, _) in crate::dsp::Step::ALL {
        let n = r.app.chart.series[0].steps.len();
        r.picture();
        r.press_seen("Filter ⏷");
        r.press(name);
        assert!(r.app.chart.series.iter().any(|s| s.steps.len() == n + 1), "{name}");
        r.app.chart.series.iter_mut().for_each(|s| s.steps.clear());
    }
}

#[test]
fn best_fit_im_fenster_und_zurueck() {
    let (_t, mut r) = drawn();
    r.app.chart.fit_opts.scale = true;
    r.works("Best-Fit …");
    r.until(|a| !a.chart.busy());
    r.press("Anwenden");
    // Welche Datei zuerst geladen und damit Bezug ist, steht nicht fest.
    let fitted = r.app.chart.series[1].factor;
    assert!((fitted - 0.5).abs() < 0.01 || (fitted - 2.0).abs() < 0.01, "{fitted}");
    // Im Menüband gibt es zwei: Der linke geht schrittweise, der rechte nimmt alles zurück.
    r.picture();
    r.texts.retain(|t| t.1.left() > 600.0);
    r.press_seen("Rückgängig");
    assert_eq!(r.app.chart.series[1].factor, 1.0);
    assert!(!r.app.chart.displaced());
    r.picture();
    r.texts.retain(|t| t.1.left() < 600.0);
    r.press_seen("Rückgängig");
    assert_eq!(r.app.chart.series[1].factor, fitted);
}

#[test]
fn menueband_tabelle_und_heatmap() {
    let (_t, files) = two_files();
    let mut r = Run::new(&files);
    for t in ["Einlesen", "Abbrechen", "Export", "Abbrechen", "Suchen", "Berechnete\nSpalte", "Abbrechen", "Spalte\nfiltern", "Abbrechen"] {
        r.works(t);
    }
    r.app.find.open = false;
    for (_, n) in SUMMARIES {
        r.pick("Kennwert-\nzeile ⏷", n);
    }
    r.works("Als\nDiagramm");
    for mode in [Mode::Heatmap, Mode::Solid] {
        r.app.mode = mode;
        r.until(|a| a.open.iter().any(|o| o.surface.is_some()));
        let own: &[&str] = if mode == Mode::Solid { &["Oben", "Vorne", "Seite", "Schräg"] } else { &["Gleicher\nMaßstab", "Gleicher\nMaßstab"] };
        for t in own.iter().copied().chain(["Alle Profile\nladen", "Minimum", "Maximum", "Abweichung", "Ebene", "Aus", "Ausreißer\nentfernen"]) {
            r.works(t);
        }
        r.press_key(egui::Key::Escape);
        r.app.open.iter_mut().for_each(|o| o.surface = None);
    }
}

/// Im Diagramm markierte Punkte verschwinden aus beiden Tabellen und kommen gemeinsam zurück.
#[test]
fn punkte_in_zwei_dateien_loeschen() {
    let (_t, files) = two_files();
    let mut r = Run::new(&files);
    r.app.mode = Mode::Chart;
    {
        let App { chart, open, .. } = &mut r.app;
        let docs: Vec<&Document> = open.iter().map(|o| &o.doc).collect();
        docs.iter().for_each(|d| drop(chart.toggle(&docs, d.id, 1)));
    }
    r.until(|a| !a.chart.busy());
    r.press("Punkte");
    r.until(|a| !a.chart.busy());
    r.press("Punkte löschen");
    assert_eq!(r.app.chart.tool(), Some(super::super::chart::Tool::Erase));
    for rows in [false, true] {
        r.app.chart.mark_rows(&[3, 4, 9]);
        r.press(if rows { "Zeilen löschen" } else { "Werte leeren" });
        for (i, k) in [(0, 10), (1, 20)] {
            assert_eq!(r.app.open[i].doc.view.n_rows(), if rows { 48 } else { 51 });
            // Zeile 0 ist der Kopf.
            assert_eq!(r.cell(i, 4, 1), if rows { (5 * k).to_string() } else { String::new() });
            assert_eq!(r.cell(i, 3, 1), (2 * k).to_string());
            assert_eq!(r.cell(i, 4, 0), if rows { "5" } else { "3" });
        }
        assert!(r.app.chart.marked().is_empty());
        let i = r.app.pos(r.app.active).unwrap();
        if rows {
            // Der Knopf in der Leiste unter dem Diagramm, nicht der im Menüband
            r.until(|a| !a.chart.busy());
            assert!(r.texts.iter().any(|t| t.0 == "Rückgängig" && t.1.top() > 700.0));
            r.texts.retain(|t| t.1.top() > 700.0);
            r.press_seen("Rückgängig");
        } else {
            r.app.undo(i);
        }
        assert!(!r.app.open.iter().any(|o| o.doc.dirty()), "ein Schritt zurück gilt für beide Dateien");
        assert_eq!([r.cell(0, 4, 1), r.cell(1, 4, 1)], ["30", "60"]);
        r.app.redo(i);
        assert!(r.app.open.iter().all(|o| o.doc.dirty()));
        r.app.undo(i);
        r.until(|a| !a.chart.busy());
    }
}

#[test]
fn alle_dateien_schliessen() {
    let (_t, files) = two_files();
    let edit = |r: &mut Run| r.app.open.iter_mut().for_each(|o| o.doc.set_cells([(1, 1, "777".to_owned())]));
    let saved = || files.iter().filter(|f| std::fs::read_to_string(f).unwrap().contains("777")).count();
    // Ohne Änderungen kommt keine Frage.
    let mut r = Run::new(&files);
    r.press("✕  Alle schließen");
    assert!(r.app.open.is_empty() && r.app.confirm.is_none());

    let mut r = Run::new(&files);
    edit(&mut r);
    r.press("✕  Alle schließen");
    assert_eq!(r.app.open.len(), 2);
    r.press("Abbrechen");
    assert!(r.app.open.len() == 2 && r.app.confirm.is_none());
    r.press("✕  Alle schließen");
    r.press("Ohne Speichern schließen");
    assert!(r.app.open.is_empty());
    assert_eq!(saved(), 0);

    let mut r = Run::new(&files);
    edit(&mut r);
    r.press("✕  Alle schließen");
    r.press("Speichern und schließen");
    r.until(|a| a.open.is_empty());
    assert_eq!(saved(), 2);
    assert!(r.app.closing.is_empty());
}

#[test]
fn stelle_der_berechneten_spalte() {
    assert_eq!([Place::Beside, Place::End, Place::Replace].map(|p| p.index(Some(2), 9)), [3, 9, 2]);
    // In einer anderen Datei kann die Ausgangsspalte fehlen.
    assert_eq!(Place::Beside.index(None, 9), 9);

    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("t.csv");
    std::fs::write(&p, "A;B;C\n1;2;3\n4;5;6\n").unwrap();
    let mut d = Document::open(&p).unwrap();
    d.wait_index();
    let at = Place::End.index(Some(0), d.view.n_cols());
    d.add_formula_col(at, "Summe", "", "[A] + [C]").unwrap();
    d.recalc();
    assert_eq!((d.view.n_cols(), d.view.col_name(3).as_str(), d.view.cell(2, 3).as_str()), (4, "Summe", "10"));
}
