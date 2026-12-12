//! Bedienung ohne Fenster: simulierte Maus- und Tastatureingaben.

use super::chart::Chart;
use super::surface::Surface;
use super::table::{self, TableState};
use crate::core::doc::Document;
use crate::core::view::Axis;
use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Ui, pos2, vec2};
use std::time::Duration;

struct Bench {
    ctx: egui::Context,
    time: f64,
}

impl Bench {
    fn new() -> Self {
        Self { ctx: egui::Context::default(), time: 0.0 }
    }

    fn frame(&mut self, events: Vec<Event>, mods: Modifiers, f: &mut dyn FnMut(&mut Ui)) {
        self.time += 0.05;
        let events = std::iter::once(Event::ModifiersChanged(mods)).chain(events).collect();
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))),
            time: Some(self.time),
            events,
            focused: true,
            ..Default::default()
        };
        let mut out = self.ctx.run_ui(input, |ui| f(ui));
        out.textures_delta.clear(); // es gibt keine Grafikkarte
    }

    fn click(&mut self, p: Pos2, f: &mut dyn FnMut(&mut Ui)) {
        self.frame(vec![Event::PointerMoved(p)], Modifiers::NONE, f);
        for pressed in [true, false] {
            let e = Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![e], Modifiers::NONE, f);
        }
    }

    fn key(&mut self, key: Key, mods: Modifiers, f: &mut dyn FnMut(&mut Ui)) {
        let e = Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: mods };
        self.frame(vec![e], mods, f);
        self.frame(vec![], Modifiers::NONE, f);
    }

    fn drag(&mut self, a: Pos2, b: Pos2, mods: Modifiers, f: &mut dyn FnMut(&mut Ui)) {
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: mods };
        self.frame(vec![Event::PointerMoved(a)], mods, f);
        self.frame(vec![button(a, true)], mods, f);
        for k in 1..=10 {
            self.frame(vec![Event::PointerMoved(a + (b - a) * (k as f32 / 10.0))], mods, f);
        }
        self.frame(vec![button(b, false)], mods, f);
    }
}

fn doc(text: &str) -> (tempfile::TempDir, Document) {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("t.csv");
    std::fs::write(&p, text).unwrap();
    let mut d = Document::open(&p).unwrap();
    d.wait_index();
    (t, d)
}

fn kurve() -> String {
    (0..1000).fold("Zeit;Kraft\n".into(), |s, i| s + &format!("{};{}\n", i, i * 2))
}

#[test]
fn tabelle_bearbeiten() {
    let (_t, mut d) = doc(&kurve());
    let mut st = TableState::default();
    let mut b = Bench::new();
    let mut ui = |ui: &mut Ui| {
        table::show(ui, &mut d, &mut st);
    };
    b.frame(vec![], Modifiers::NONE, &mut ui);
    b.click(pos2(100.0, 110.0), &mut ui); // vierte Zeile, erste Spalte
    b.frame(vec![Event::Text("4".into())], Modifiers::NONE, &mut ui);
    b.frame(vec![], Modifiers::NONE, &mut ui);
    b.frame(vec![Event::Text("2,5".into())], Modifiers::NONE, &mut ui);
    b.key(Key::Enter, Modifiers::NONE, &mut ui);
    b.frame(vec![Event::Paste("7\t8\r\n9\t10\r\n".into())], Modifiers::NONE, &mut ui);
    b.key(Key::ArrowDown, Modifiers::NONE, &mut ui);
    b.key(Key::ArrowDown, Modifiers::NONE, &mut ui);
    b.key(Key::ArrowRight, Modifiers::SHIFT, &mut ui);
    b.key(Key::Delete, Modifiers::NONE, &mut ui);
    b.key(Key::End, Modifiers::COMMAND, &mut ui);
    assert_eq!(st.cursor, (1000, 1));
    assert_eq!(d.view.cell(3, 0), "42,5");
    assert_eq!((d.view.cell(4, 0), d.view.cell(5, 1)), ("7".into(), "10".into()));
    assert_eq!((d.view.cell(6, 0), d.view.cell(6, 1)), (String::new(), String::new()));
    assert_eq!(d.view.cell(7, 0), "6");
    for _ in 0..3 {
        d.undo();
    }
    assert!(!d.dirty(), "drei Bearbeitungen, drei Schritte zurück");
}

fn settle(b: &mut Bench, c: &mut Chart, d: &Document) {
    settle_all(b, c, &[d]);
}

fn settle_all(b: &mut Bench, c: &mut Chart, d: &[&Document]) {
    for _ in 0..200 {
        c.update(d);
        b.frame(vec![], Modifiers::NONE, &mut |ui| c.show(ui, d, false));
        if !c.busy() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..4 {
        b.frame(vec![], Modifiers::NONE, &mut |ui| c.show(ui, d, false));
    }
}

#[test]
fn kurve_mit_der_maus_verschieben() {
    let (_t, d) = doc(&kurve());
    let mut b = Bench::new();
    let mut c = Chart::default();
    c.toggle(&[&d], d.id, 1);
    settle(&mut b, &mut c, &d);
    let (p, q) = (pos2(500.0, 350.0), pos2(600.0, 300.0));
    // Ohne Umschalttaste bewegt sich nur die Ansicht.
    b.drag(p, q, Modifiers::NONE, &mut |ui| c.show(ui, &[&d], false));
    assert_eq!((c.series[0].dx, c.series[0].dy), (0.0, 0.0));
    b.drag(q, p, Modifiers::NONE, &mut |ui| c.show(ui, &[&d], false));
    b.drag(p, q, Modifiers::SHIFT, &mut |ui| c.show(ui, &[&d], false));
    let (dx, dy) = (c.series[0].dx, c.series[0].dy);
    // Etwa 940 Bildpunkte für gut 1000 X-Einheiten, 650 für gut 2200 Y-Einheiten
    assert!((60.0..160.0).contains(&dx), "{dx}");
    assert!((100.0..260.0).contains(&dy), "{dy}");
}

#[test]
fn diagrammformen_und_vorverarbeitung() {
    use super::chart::Form;
    let (_t, mut d) = doc(&kurve());
    let mut b = Bench::new();
    let mut c = Chart::default();
    c.toggle(&[&d], d.id, 1);
    for form in [Form::Line, Form::Scatter, Form::Bar, Form::Histogram, Form::Spectrum] {
        c.form = form;
        settle(&mut b, &mut c, &d);
        b.frame(vec![], Modifiers::NONE, &mut |ui| {
            c.side_panel(ui, &[&d], true);
        });
    }
    // Änderung in der Tabelle erreicht das Diagramm; Löschen der Spalte entfernt die Kurve.
    d.set_cells([(500, 1, "99999".into())]);
    settle(&mut b, &mut c, &d);
    assert_eq!(c.max_y(0), Some(99999.0));
    d.delete_cols(1..2);
    settle(&mut b, &mut c, &d);
    assert!(c.series.is_empty());
}

#[test]
fn heatmap_laedt_details_beim_zoomen() {
    let row = |y: usize| (0..100).map(|x| if (x, y) == (50, 5000) { "77".into() } else { format!("{}", x % 5) }).collect::<Vec<String>>();
    let text: String = (0..10_000).map(|y| row(y).join(";") + "\n").collect();
    let (_t, d) = doc(&text);
    let mut b = Bench::new();
    let mut s = Surface::new(&d);
    let budget = 20_000; // erzwingt 50 Zeilen je Zelle
    let run = |b: &mut Bench, s: &mut Surface, ev: Vec<Event>| {
        b.frame(ev, Modifiers::NONE, &mut |ui| s.heatmap(ui, &d, budget));
        std::thread::sleep(Duration::from_millis(5));
    };
    for _ in 0..100 {
        run(&mut b, &mut s, vec![]);
    }
    assert!(s.is_complete());
    assert!(s.shown_max().unwrap() < 10.0, "Mittelwert der Übersicht glättet die Spitze");
    let c = pos2(530.0, 330.0);
    run(&mut b, &mut s, vec![Event::PointerMoved(c)]);
    for _ in 0..8 {
        run(&mut b, &mut s, vec![Event::Zoom(1.5)]);
    }
    for _ in 0..100 {
        run(&mut b, &mut s, vec![]);
    }
    let v = s.view_rows();
    assert!(v.1 - v.0 < 600.0, "hineingezoomt: {v:?}");
    if v.0 < 5000.0 && v.1 > 5001.0 {
        assert_eq!(s.shown_max(), Some(77.0), "Originalwert erscheint");
    } else {
        panic!("Ausschnitt verfehlt die Spitze: {v:?}");
    }
}

#[test]
fn zahlenfeld_nimmt_komma_und_punkt() {
    for (text, soll) in [("1,5", 1.5), ("1.5", 1.5), ("1.000,25", 1000.25), ("\u{2212}2,5", -2.5)] {
        let mut b = Bench::new();
        let mut v = 0.0f64;
        let mut f = |ui: &mut Ui| {
            ui.put(Rect::from_min_size(pos2(100.0, 100.0), vec2(80.0, 20.0)), super::num(&mut v));
        };
        b.frame(vec![], Modifiers::NONE, &mut f);
        b.click(pos2(140.0, 110.0), &mut f);
        b.frame(vec![], Modifiers::NONE, &mut f);
        b.key(Key::A, Modifiers::COMMAND, &mut f);
        b.frame(vec![Event::Text(text.into())], Modifiers::NONE, &mut f);
        b.key(Key::Enter, Modifiers::NONE, &mut f);
        assert_eq!(v, soll, "{text}");
    }
}

#[test]
fn heatmap_mit_achsen_aus_spalten() {
    let head = (0..20).map(|i| format!("P{i}")).collect::<Vec<_>>().join(";");
    let row = |y: usize| format!("12.12.2026;08:{:02}:{:02};fest;{},5;", y / 60, y % 60, y) + &(0..20).map(|x| (x + y).to_string()).collect::<Vec<_>>().join(";");
    let text = format!("Datum;Uhrzeit;Art;Y;{head}\n") + &(0..200).map(|y| row(y) + "\n").collect::<String>();
    let (_t, d) = doc(&text);
    let mut b = Bench::new();
    let mut s = Surface::new(&d);
    let settle = |b: &mut Bench, s: &mut Surface| {
        for _ in 0..40 {
            b.frame(vec![], Modifiers::NONE, &mut |ui| {
                egui::Panel::right("r").show(ui, |ui| s.side_panel(ui, &d, true));
                s.heatmap(ui, &d, 1_000_000);
            });
            std::thread::sleep(Duration::from_millis(3));
        }
    };
    settle(&mut b, &mut s);
    assert!(s.is_complete());
    assert_eq!(s.axis_texts()[1], ("Y".into(), 0.5, 1.0));

    // X aus Datum + Uhrzeit, Klick öffnet die Schnitte
    (s.spec.x, s.spec.y) = (d.view.date_clock().unwrap(), Axis::Row);
    settle(&mut b, &mut s);
    let [x, y] = s.axis_texts();
    assert_eq!((x.0.as_str(), x.2, y.0.as_str()), ("Datum + Uhrzeit", 1.0, "Spalte"));
    assert_eq!(s.shown_max(), Some(218.0));
    b.click(pos2(300.0, 300.0), &mut |ui| s.heatmap(ui, &d, 1_000_000));
    settle(&mut b, &mut s);
    assert!(s.has_cursor());

    // Unbrauchbare Spalte: Meldung und zurück zur vorigen Auswahl
    s.spec.x = Axis::Col(d.view.col_src(2));
    settle(&mut b, &mut s);
    assert!(s.error().unwrap().contains("Art"), "{:?}", s.error());
    assert_eq!(s.axis_texts()[0].0, "Datum + Uhrzeit");
}

#[test]
fn diagramm_mit_datum_und_uhrzeit() {
    let text = "Datum;Uhrzeit;Wert\n31.12.2026;23:59:59;1\n01.01.2027;00:00:00;2\n01.01.2027;00:00:01;3\n";
    let (_t, d) = doc(text);
    let mut b = Bench::new();
    let mut c = Chart::default();
    c.toggle(&[&d], d.id, 2);
    settle(&mut b, &mut c, &d);
    assert_eq!(c.default_x[&d.id], Axis::Pair(d.view.col_src(0), d.view.col_src(1)));
    let x = c.series[0].curve_x().unwrap();
    assert_eq!((x[1] - x[0], x[2] - x[1]), (1.0, 1.0));
}

/// Kopf in Zeile 1, Parameterblock, Messwerte ab Zeile 22; Plateau mit steilem Abfall bei `knick`.
fn versuch(rows: usize, knick: f64, hoehe: f64) -> String {
    let mut s = String::from("CSV.Datum;CSV.Zeitstempel;CSV.Position;CSV.Kraft\nBlock START;***;0.000;0.000\n");
    (0..18).for_each(|i| s += &format!("Parameter {i};{}.000;0.000;0.000\n", i * 600));
    s += "Block ENDE;***;0.000;0.000\n";
    for i in 0..rows {
        let y = if (i as f64) < knick { hoehe } else { (hoehe - (i as f64 - knick) * 12.0).max(0.0) };
        s += &format!("17.08.2026;08:55:{:02}:{:03};{}.5;{y:.3}\n", i / 100 % 60, i % 100 * 10, i);
    }
    s
}

#[test]
fn zwei_dateien_liegen_aufeinander() {
    let ((_a, d1), (_b, d2), (_c, d3)) = (doc(&versuch(230, 150.0, 200.0)), doc(&versuch(260, 160.0, 195.0)), doc(&versuch(240, 155.0, 190.0)));
    assert_eq!((d1.view.fmt.header_row, d1.view.fmt.data_start, d1.view.n_data_rows()), (Some(0), 21, 230));
    let mut b = Bench::new();
    let mut c = Chart::default();
    let two = [&d1, &d2];
    // Ein Haken genügt für beide Dateien.
    assert!(c.toggle(&two, d1.id, 3).is_empty());
    settle_all(&mut b, &mut c, &two);
    assert_eq!(c.series.len(), 2);
    // Auch nach dem Wechsel der X-Achse passt die Ansicht zu den neuen Werten.
    c.set_x(&two, d2.id, Axis::Row);
    settle_all(&mut b, &mut c, &two);
    for (s, n) in c.series.iter().zip([230.0, 260.0]) {
        let l = s.limits().unwrap();
        assert_eq!((l[0], l[1]), (1.0, n));
    }
    let v = c.shown_bounds();
    assert!(v[0] > -10.0 && v[1] < 270.0 && v[3] < 220.0, "{v:?}");
    // Eine später geöffnete Datei übernimmt Spalte, X-Achse und Vorverarbeitung.
    let steps = vec![crate::dsp::Step::MovingAvg(5)];
    c.set_steps(0, steps.clone());
    let three = [&d1, &d2, &d3];
    settle_all(&mut b, &mut c, &three);
    assert_eq!(c.series.len(), 3);
    assert!(c.series.iter().all(|s| s.steps == steps));
    assert_eq!(c.default_x[&d3.id], Axis::Row);
    // „Nur diese Datei“ lässt die anderen in Ruhe, auch nach dem Zurückschalten.
    c.set_all(&three, d1.id, false);
    c.set_steps(0, vec![]);
    assert_eq!(c.series[1].steps, steps);
    c.set_all(&three, d1.id, true);
    c.set_steps(1, vec![crate::dsp::Step::Abs]);
    assert_eq!((c.series[0].steps.len(), c.series[2].steps.len()), (0, 1));
    assert_eq!(c.series[2].steps, c.series[1].steps);
    c.toggle(&three, d1.id, 3);
    assert!(c.series.is_empty());
}

#[test]
fn zoomen_mit_dem_mausrad() {
    let (_t, d) = doc(&kurve());
    let mut b = Bench::new();
    let mut c = Chart::default();
    c.toggle(&[&d], d.id, 1);
    settle(&mut b, &mut c, &d);
    let wheel = |b: &mut Bench, c: &mut Chart, m: Modifiers| {
        b.frame(vec![Event::PointerMoved(pos2(500.0, 350.0))], m, &mut |ui| c.show(ui, &[&d], false));
        let e = Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, 120.0), modifiers: m, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown };
        b.frame(vec![e], m, &mut |ui| c.show(ui, &[&d], false));
        for _ in 0..20 {
            b.frame(vec![], m, &mut |ui| c.show(ui, &[&d], false));
        }
        c.shown_bounds()
    };
    let size = |v: [f64; 4]| (v[1] - v[0], v[3] - v[2]);
    let v0 = size(c.shown_bounds());
    let v1 = size(wheel(&mut b, &mut c, Modifiers::NONE));
    assert!(v1.0 < v0.0 * 0.8 && v1.1 < v0.1 * 0.8, "{v0:?} {v1:?}");
    let v2 = size(wheel(&mut b, &mut c, Modifiers::COMMAND));
    assert!(v2.0 < v1.0 * 0.95 && (v2.1 / v1.1 - 1.0).abs() < 1e-6, "Strg zoomt nur X: {v1:?} {v2:?}");
    let v3 = size(wheel(&mut b, &mut c, Modifiers::SHIFT));
    assert!(v3.1 < v2.1 * 0.95 && (v3.0 / v2.0 - 1.0).abs() < 1e-6, "Umschalt zoomt nur Y: {v2:?} {v3:?}");
}

#[test]
fn einrasten_an_knicken() {
    let ((_a, d1), (_b, d2)) = (doc(&versuch(230, 150.0, 200.0)), doc(&versuch(260, 170.0, 190.0)));
    let docs = [&d1, &d2];
    let mut b = Bench::new();
    let mut c = Chart::default();
    c.toggle(&docs, d1.id, 3);
    c.set_x(&docs, d1.id, Axis::Row);
    settle_all(&mut b, &mut c, &docs);
    // Knick der zweiten Kurve: Zeile 171, Höhe 190. Ziel: Zeile 151, Höhe 200.
    let v = c.shown_bounds();
    let size = vec2(914.0, 640.0);
    let px = |dx: f64, dy: f64| vec2((dx / (v[1] - v[0])) as f32 * size.x, -(dy / (v[3] - v[2])) as f32 * size.y);
    let start = pos2(78.0 + ((60.0 - v[0]) / (v[1] - v[0])) as f32 * size.x, 8.0 + ((v[3] - 190.0) / (v[3] - v[2])) as f32 * size.y);
    b.drag(start, start + px(-20.0, 10.0) + vec2(5.0, 4.0), Modifiers::SHIFT, &mut |ui| c.show(ui, &docs, false));
    let s = c.series.iter().find(|s| s.doc == d2.id).unwrap();
    assert!((s.dx + 20.0).abs() < 0.01 && (s.dy - 10.0).abs() < 0.01, "{} {}", s.dx, s.dy);
    // Mit der Alt-Taste bleibt die Kurve, wo die Maus sie hinlegt.
    let alt = Modifiers { alt: true, shift: true, ..Default::default() };
    let at = start + px(-20.0, 10.0);
    b.drag(at, at + vec2(9.0, 5.0), alt, &mut |ui| c.show(ui, &docs, false));
    let moved: Vec<f64> = c.series.iter().map(|s| s.dx).collect();
    assert!(moved.iter().any(|x| (x + 20.0).abs() > 0.3 && x.abs() > 0.3), "{moved:?}");
}

#[test]
fn formel_mit_der_maus() {
    let (_t, mut d) = doc(&kurve());
    let mut st = TableState::default();
    let mut b = Bench::new();
    {
        let mut ui = |ui: &mut Ui| {
            table::show(ui, &mut d, &mut st);
        };
        b.frame(vec![], Modifiers::NONE, &mut ui);
        b.click(pos2(100.0, 110.0), &mut ui); // A4
        b.frame(vec![Event::Text("=".into())], Modifiers::NONE, &mut ui);
        b.frame(vec![], Modifiers::NONE, &mut ui);
        b.frame(vec![Event::Text("SUMME(".into())], Modifiers::NONE, &mut ui);
        // Zellen B5 bis B7 mit der Maus aufziehen
        b.drag(pos2(170.0, 130.0), pos2(170.0, 172.0), Modifiers::NONE, &mut ui);
        b.frame(vec![], Modifiers::NONE, &mut ui);
        b.frame(vec![Event::Text(")".into())], Modifiers::NONE, &mut ui);
        b.key(Key::Enter, Modifiers::NONE, &mut ui);
    }
    d.recalc();
    assert_eq!(d.cell_formula(3, 0).map(|f| f.0), Some("=SUMME(B5:B7)".into()));
    assert_eq!(d.view.cell(3, 0), "24");
}

#[test]
fn einlesemenue_und_gemerkte_einstellungen() {
    use super::import::{Import, Profile, signature};
    use crate::core::timefmt::Pattern;
    use crate::core::view::ColType;
    let text = |n: usize| {
        let mut s = String::from("Kennung;x\nStempel;Wert\n");
        (0..n).for_each(|i| s += &format!("2026~08~17 08h{:02};{i},5\n", i % 60));
        s
    };
    let ((_a, d1), (_b, mut d2)) = (doc(&text(40)), doc(&text(70)));
    assert_eq!(signature(&d1), signature(&d2));
    let mut b = Bench::new();
    let mut m = Import::new(&d1, Some(0), true);
    let mut got = None;
    // Das Fenster zeichnet ohne Fehler und wendet ohne Klick nichts an.
    for _ in 0..3 {
        b.frame(vec![], Modifiers::NONE, &mut |ui| got = m.ui(ui, &d1, &[d1.id, d2.id]));
    }
    assert!(got.is_none());
    let mut r = m.read_as(&d1);
    let p = Pattern::new("JJJJ~MM~TT hh'h'mm").unwrap();
    r.types = vec![("Stempel".into(), ColType { kind: p.kind, pattern: Some(std::sync::Arc::new(p)) })];
    // Über die Einstellungsdatei gespeichert und auf die zweite Datei angewendet
    let json = serde_json::to_string(&r.profile(&d1.detected)).unwrap();
    let r = serde_json::from_str::<Profile>(&json).unwrap().read_as(d2.id);
    d2.set_format(r.format_for(&d2.view.fmt));
    d2.set_types(r.types.into_iter().map(|(_, t)| (d1.view.col_src(0), Some(t))));
    let v = d2.view.cell_values(d2.view.fmt.data_start..d2.view.fmt.data_start + 2, 0..1);
    assert_eq!(v[1] - v[0], 60.0);
}
