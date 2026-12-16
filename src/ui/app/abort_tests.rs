//! Abbrechen mit Escape

use super::*;

/// Wertet so viele Bilder aus, bis `done` gilt.
fn run(app: &mut App, ctx: &Context, escape: bool, done: impl Fn(&App) -> bool) {
    for k in 0..2000 {
        let mut input = egui::RawInput { focused: true, time: Some(ctx.input(|i| i.time) + 0.05), ..Default::default() };
        if escape && k == 0 {
            let e = |pressed| egui::Event::Key { key: Key::Escape, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
            input.events = vec![e(true), e(false)];
        }
        let mut out = ctx.run_ui(input, |ui| {
            app.poll(ui.ctx());
            app.shortcuts(ui.ctx());
        });
        out.textures_delta.clear();
        if done(app) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("wird nicht fertig");
}

fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |t| t.0.as_str())
}

/// Eine Aufgabe, die erst endet, wenn sie abgebrochen wird.
fn endless<T: Send + 'static>(end: T) -> Job<T> {
    Job::spawn("Test", move |p| {
        while !p.cancelled() {
            std::thread::sleep(Duration::from_millis(1));
        }
        end
    })
}

fn vorlage(n: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/daten").join(n)
}

#[test]
fn andere_dateitypen_oeffnen_und_speichern() {
    let t = tempfile::tempdir().unwrap();
    let ctx = Context::default();
    let mut app = App::with(Settings::default(), None);
    // MATLAB fragt nach den Variablen.
    let src = t.path().join("v7.mat");
    std::fs::copy(vorlage("v7.mat"), &src).unwrap();
    let before = std::fs::read(&src).unwrap();
    app.open_path(&src);
    run(&mut app, &ctx, false, |a| a.opening.is_empty() && !a.choices.is_empty());
    let c = app.choices.remove(0);
    for o in c.origins() {
        app.open_origin(c.path.clone(), o);
    }
    run(&mut app, &ctx, false, |a| a.opening.is_empty() && a.open.iter().all(|o| o.doc.ready()));
    assert_eq!((app.open.len(), app.open[0].doc.view.n_data_rows()), (1, 100));
    // Dieselbe Auswahl öffnet keinen zweiten Reiter, die Datei selbst lässt sich nicht überschreiben.
    app.open_origin(c.path.clone(), c.origins().remove(0));
    assert!(app.opening.is_empty());
    let o = SaveOpts::like(&app.open[0].doc.view);
    app.start_save(0, src.clone(), o.clone(), true);
    assert!(app.saving.is_none() && toast(&app).contains("ursprüngliche Datei"), "{}", toast(&app));

    // Nach dem Speichern ist der Reiter eine gewöhnliche CSV mit demselben Inhalt.
    app.open[0].doc.set_cells([(1, 0, "42".to_owned())]);
    let (want, out) = (app.open[0].doc.view.cell(100, 1).to_string(), t.path().join(files::csv_name(&app.open[0].doc.name)));
    app.start_save(0, out.clone(), o, true);
    run(&mut app, &ctx, false, |a| a.saving.is_none() && a.open[0].doc.ready());
    let d = &app.open[0].doc;
    assert!(d.origin.is_none() && d.path == out && !d.dirty(), "{:?}", d.path);
    assert_eq!((d.view.cell(1, 0).as_ref(), d.view.cell(100, 1).to_string()), ("42", want));
    assert_eq!(std::fs::read(&src).unwrap(), before);

    // Eine Binärdatei fragt nach dem Aufbau, danach öffnen sich gleiche Dateien von selbst.
    let bin = t.path().join("a.bin");
    std::fs::write(&bin, (0..100).flat_map(|i| (i as f64).to_le_bytes()).collect::<Vec<u8>>()).unwrap();
    std::fs::copy(&bin, t.path().join("b.bin")).unwrap();
    app.open_path(&bin);
    run(&mut app, &ctx, false, |a| a.opening.is_empty() && !a.builds.is_empty());
    let b = app.builds.remove(0);
    app.settings.layouts.insert(files::extension(&b.path), b.layout.clone());
    app.open_path(&t.path().join("b.bin"));
    run(&mut app, &ctx, false, |a| a.opening.is_empty() && a.open.len() == 2 && a.open[1].doc.ready());
    assert_eq!(app.open[1].doc.view.cell(100, 0), "99");
    assert_eq!(files::csv_name("a.csv.gz"), "a.csv");
    assert_eq!(files::csv_name("m.xlsx · Blatt 1/2"), "m.xlsx - Blatt 1_2.csv");
}

#[test]
fn escape_bricht_ab() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("t.csv");
    let text = (0..3000).fold("A;B\n".to_owned(), |s, i| s + &format!("{i};{}\n", i * 2));
    std::fs::write(&path, &text).unwrap();
    let ctx = Context::default();
    let mut app = App::with(Settings::default(), None);
    app.open_path(&path);
    run(&mut app, &ctx, false, |a| a.open.first().is_some_and(|o| o.doc.ready()));
    let id = app.active;

    // Ohne laufende Arbeit geschieht nichts.
    run(&mut app, &ctx, true, |_| true);
    assert_eq!((toast(&app), app.open.len()), ("", 1));

    app.find.job = Some((id, endless(None)));
    assert!(app.work().is_some());
    run(&mut app, &ctx, true, |_| true);
    assert!(app.work().is_none() && toast(&app).contains("Suche abgebrochen"), "{}", toast(&app));

    // Während einer Eingabe gehört Escape dem Eingabefeld.
    app.find.job = Some((id, endless(None)));
    app.bar.editing = true;
    run(&mut app, &ctx, true, |_| true);
    assert!(app.find.job.is_some());
    app.bar.editing = false;

    // Die vorderste Arbeit endet zuerst, die übrige läuft weiter.
    let job = endless(None);
    app.computing.push(Computing { doc: id, rev: 0, at: 0, replace: false, name: "N".into(), unit: String::new(), note: String::new(), made: None, job });
    run(&mut app, &ctx, true, |_| true);
    assert!(app.computing.is_empty() && app.find.job.is_some());
    run(&mut app, &ctx, true, |_| true);
    assert!(app.find.job.is_none());

    // Formeln ruhen nach dem Abbruch bis zur nächsten Änderung.
    app.open[0].doc.add_formula_col(2, "C", "", "[A] + [B]").unwrap();
    app.open[0].calc = Some((app.open[0].doc.revision, endless(None)));
    run(&mut app, &ctx, true, |_| true);
    for _ in 0..5 {
        run(&mut app, &ctx, false, |_| true);
    }
    assert!(app.open[0].calc.is_none() && app.open[0].doc.calc_pending());
    app.open[0].doc.set_cells([(1, 0, "5".to_owned())]);
    run(&mut app, &ctx, false, |a| !a.open[0].doc.calc_pending());
    assert_eq!(app.open[0].doc.view.cell(1, 2), "5");

    // Abgebrochenes Speichern lässt die Datei stehen.
    let (v, out) = (app.open[0].doc.view.clone(), path.clone());
    app.saving = Some(Job::spawn("Speichern", move |p| {
        while !p.cancelled() {
            std::thread::sleep(Duration::from_millis(1));
        }
        let result = save::save(&v, &out, &SaveOpts::like(&v), p).map_err(|e| e.to_string());
        SaveDone { doc: id, path: out, reopen: true, rev: 0, order: vec![], result }
    }));
    run(&mut app, &ctx, true, |a| a.saving.is_none());
    assert!(toast(&app).starts_with("Speichern abgebrochen"), "{}", toast(&app));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1, "Nebendatei blieb liegen");
}
