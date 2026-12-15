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
    /// Texte des letzten Bilds und wo sie stehen
    texts: Vec<(String, Rect)>,
}

fn collect_texts(s: &egui::Shape, out: &mut Vec<(String, Rect)>) {
    match s {
        egui::Shape::Text(t) => out.push((t.galley.text().to_owned(), t.visual_bounding_rect())),
        egui::Shape::Vec(v) => v.iter().for_each(|s| collect_texts(s, out)),
        _ => {}
    }
}

impl Bench {
    fn new() -> Self {
        Self { ctx: egui::Context::default(), time: 0.0, texts: vec![] }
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
        self.texts.clear();
        out.shapes.iter().for_each(|s| collect_texts(&s.shape, &mut self.texts));
    }

    /// Mitte einer Beschriftung; die zuletzt gezeichnete liegt oben.
    fn text(&self, t: &str) -> Pos2 {
        self.texts.iter().rev().find(|x| x.0 == t).unwrap_or_else(|| panic!("„{t}“ fehlt")).1.center()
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
fn verschieben_rueckgaengig() {
    let (_t, d) = doc(&kurve());
    let mut b = Bench::new();
    let mut c = Chart::default();
    c.toggle(&[&d], d.id, 1);
    settle(&mut b, &mut c, &d);
    assert!(!c.can_undo_move(&d));
    let at = |c: &Chart| [c.series[0].dx, c.series[0].dy];
    let mut seen = vec![at(&c)];
    for _ in 0..2 {
        b.drag(pos2(500.0, 350.0), pos2(560.0, 300.0), Modifiers::SHIFT, &mut |ui| c.show(ui, &[&d], false));
        settle(&mut b, &mut c, &d);
        seen.push(at(&c));
    }
    assert!(seen[0] != seen[1] && seen[1] != seen[2]);
    // Jeder Zug ist genau ein Schritt.
    for k in [1, 0] {
        assert!(c.can_undo_move(&d));
        c.undo_move();
        settle(&mut b, &mut c, &d);
        assert_eq!(at(&c), seen[k]);
    }
    assert!(!c.can_undo_move(&d) && c.can_redo_move());
    c.redo_move(&[&d]);
    settle(&mut b, &mut c, &d);
    assert_eq!(at(&c), seen[1]);
}

/// Auf eigenen Achsen wandert nur die Achse, die Werte der Kurven bleiben.
#[test]
fn eigene_achsen() {
    use super::chart::OwnY;
    let (_t, d) = doc(&(0..1000).fold(String::from("Zeit;Kraft;Weg\n"), |s, i| s + &format!("{};{};{}\n", i, i * 2, 5.0 - i as f64 / 1000.0)));
    let (_u, e) = doc(&(0..1000).fold(String::from("Zeit;Kraft;Weg\n"), |s, i| s + &format!("{};{};{}\n", 1_000_000 + i, i * 2, i)));
    let docs = [&d, &e];
    let mut b = Bench::new();
    let mut c = Chart::default();
    c.toggle(&docs, d.id, 1);
    c.toggle(&docs, d.id, 2);
    c.toggle(&docs, e.id, 1);
    c.set_one_plot();
    c.set_axes(OwnY::Curve, true);
    settle_all(&mut b, &mut c, &docs);
    // Alle Kurven füllen die Höhe, und die zweite Datei beginnt an derselben Stelle.
    let v = c.shown_bounds();
    assert!(v[0] > -100.0 && v[1] < 1100.0 && v[3] < 2300.0, "{v:?}");
    let (from, to) = (c.drawn(1), c.drawn(2));
    assert!((from[2] - 0.0).abs() < 1e-6 && (from[3] - 1998.0).abs() < 1e-6, "{from:?}");
    assert!(to[0].abs() < 1e-6 && (to[1] - 999.0).abs() < 1e-6, "{to:?}");
    // Die Kurve „Weg“ fällt von links oben nach rechts unten.
    b.drag(pos2(330.0, 190.0), pos2(380.0, 130.0), Modifiers::SHIFT, &mut |ui| c.show(ui, &docs, false));
    settle_all(&mut b, &mut c, &docs);
    assert!(c.series.iter().all(|s| (s.dx, s.dy) == (0.0, 0.0)));
    let moved = c.drawn(1);
    assert!(moved[0] > from[0] + 10.0 && moved[2] > from[2] + 50.0, "{from:?} {moved:?}");
    c.undo_move();
    settle_all(&mut b, &mut c, &docs);
    assert_eq!(c.drawn(1), from);
    // Ziehen an der Achse selbst: die innerste gehört zur ersten Kurve.
    let first = c.drawn(0);
    b.drag(pos2(180.0, 300.0), pos2(180.0, 200.0), Modifiers::NONE, &mut |ui| c.show(ui, &docs, false));
    settle_all(&mut b, &mut c, &docs);
    assert!(c.drawn(0)[2] > first[2] + 100.0 && c.drawn(1) == from, "{first:?} {:?}", c.drawn(0));
}

/// Rahmen und Punkte mit der Maus wählen, danach liegt ihr Mittelwert auf Null.
#[test]
fn nullabgleich_im_diagramm_waehlen() {
    use crate::dsp::{Step, ZeroRef};
    let (_t, d) = doc(&(0..1000).fold(String::from("Zeit;Kraft\n"), |s, i| s + &format!("{};{}\n", i, 500 + i * 2)));
    let mut b = Bench::new();
    let mut c = Chart::default();
    c.toggle(&[&d], d.id, 1);
    settle(&mut b, &mut c, &d);
    c.pick_zero(0);
    settle(&mut b, &mut c, &d);
    assert_eq!(c.max_y(0), Some(2498.0), "während der Auswahl bleibt die Kurve, wie sie war");
    let areas = |c: &Chart| match &c.series[0].steps[..] {
        [Step::Zero(ZeroRef::Areas(a))] => a.clone(),
        s => panic!("{s:?}"),
    };
    let view = c.shown_bounds();
    // Oben links liegt keine Kurve, quer durch die Mitte schon.
    b.drag(pos2(150.0, 40.0), pos2(250.0, 90.0), Modifiers::NONE, &mut |ui| c.show(ui, &[&d], false));
    assert!(areas(&c).is_empty());
    b.drag(pos2(400.0, 50.0), pos2(600.0, 620.0), Modifiers::NONE, &mut |ui| c.show(ui, &[&d], false));
    let a = areas(&c);
    assert!(a.len() == 1 && a[0].x[0] > 200.0 && a[0].x[1] < 800.0 && a[0].y.is_some(), "{a:?}");
    assert_eq!(c.shown_bounds(), view, "Ziehen bewegt die Ansicht nicht");
    let mean = a[0].x[0].ceil() + a[0].x[1].floor() + 500.0;
    // Esc beendet die Auswahl, danach ist die Kurve abgeglichen.
    assert!(c.cancel().is_some() && !c.picking());
    settle(&mut b, &mut c, &d);
    assert!((c.max_y(0).unwrap() - (2498.0 - mean)).abs() < 1e-6, "{:?} {mean}", c.max_y(0));
    // Ein Klick wählt einen Punkt, der zweite nimmt ihn zurück.
    c.set_steps(0, vec![]);
    c.pick_zero(0);
    settle(&mut b, &mut c, &d);
    for n in [1, 0] {
        b.time += 1.0;
        b.click(pos2(535.0, 335.0), &mut |ui| c.show(ui, &[&d], false));
        assert_eq!(areas(&c).len(), n);
    }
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
    let (total, read, out, per) = s.counts();
    assert_eq!((total, read, out), (10_000, 10_000, 0));
    assert!(per > 5.0, "je Bildzeile {per} Profile");

    // „Alle Profile laden“ zeigt die Spitze auch in der Gesamtansicht.
    s.set_all(true);
    for _ in 0..40 {
        run(&mut b, &mut s, vec![]);
    }
    assert_eq!(s.shown_max(), Some(77.0));
    s.set_all(false);
    let c = pos2(491.0, 330.0); // Mitte des Bilds neben der Farbleiste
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
        let (total, read, out, per) = s.counts();
        assert!(total == read && total + out == 10_000 && per <= 1.01, "{total} {read} {out} {per}");
        // Einstellungen im Fenster ändern nichts, bis sie angewendet sind.
        assert!(s.spec.clean.is_none());
        // Derselbe Wert gilt als Ausreißer.
        s.set_clean(Default::default());
        for _ in 0..100 {
            run(&mut b, &mut s, vec![]);
        }
        assert!(s.shown_max().unwrap() < 10.0);
    } else {
        panic!("Ausschnitt verfehlt die Spitze: {v:?}");
    }
}

/// Nach Esc ließ sich „Anwenden“ nicht mehr drücken, weil sich die Einstellungen nicht geändert hatten.
#[test]
fn ausreisser_nach_abbruch_wieder_anwenden() {
    let row = |y: usize| (0..50).map(|x| if (x, y) == (25, 500) { "77".into() } else { format!("{}", x % 5) }).collect::<Vec<String>>();
    let (_t, d) = doc(&(0..1000).map(|y| row(y).join(";") + "\n").collect::<String>());
    let mut b = Bench::new();
    let mut s = Surface::new(&d);
    s.open_clean();
    let show = |s: &mut Surface, ui: &mut Ui| {
        s.heatmap(ui, &d, 1_000_000);
        s.windows(ui.ctx(), &d);
    };
    let wait = |b: &mut Bench, s: &mut Surface| {
        for _ in 0..60 {
            b.frame(vec![], Modifiers::NONE, &mut |ui| show(s, ui));
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    // Auf ausgelasteten Rechnern dauert das erste Bild länger.
    for _ in 0..40 {
        wait(&mut b, &mut s);
        if s.shown_max().is_some() {
            break;
        }
    }
    assert!(s.shown_max().unwrap() > 10.0);
    // Abbruch im selben Bild, in dem das Rechnen beginnt
    s.set_clean(Default::default());
    b.frame(vec![], Modifiers::NONE, &mut |ui| show(&mut s, ui));
    assert!(s.cancel(false, None).is_some());
    wait(&mut b, &mut s);
    assert!(!s.is_complete());
    b.click(b.text("Anwenden"), &mut |ui| show(&mut s, ui));
    for _ in 0..40 {
        wait(&mut b, &mut s);
        if s.is_complete() {
            break;
        }
    }
    assert!(s.is_complete() && s.shown_max().unwrap() < 10.0);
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
    let row = |y: usize| {
        format!("12.12.2026;08:{:02}:{:02};fest;{},5;", y / 60, y % 60, y) + &(0..20).map(|x| (x + y).to_string()).collect::<Vec<_>>().join(";")
    };
    let text = format!("Datum;Uhrzeit;Art;Y;{head}\n") + &(0..200).map(|y| row(y) + "\n").collect::<String>();
    let (_t, d) = doc(&text);
    let mut b = Bench::new();
    let mut s = Surface::new(&d);
    let settle = |b: &mut Bench, s: &mut Surface| {
        for _ in 0..40 {
            b.frame(vec![], Modifiers::NONE, &mut |ui| {
                egui::Panel::right("r").show(ui, |ui| s.side_panel(ui, &d, true, (0..1, 0..1)));
                s.heatmap(ui, &d, 1_000_000);
            });
            std::thread::sleep(Duration::from_millis(3));
        }
    };
    for _ in 0..20 {
        settle(&mut b, &mut s);
        if s.is_complete() {
            break;
        }
    }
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
fn profile_ohne_uhrzeit_werden_gemeldet() {
    let row = |y: usize| format!("12.12.2026;08:{:02}:{:02};", y / 60, y % 60) + &(0..20).map(|x| (x + y).to_string()).collect::<Vec<_>>().join(";");
    let head = (0..20).map(|i| format!("P{i}")).collect::<Vec<_>>().join(";");
    // Ab Zeile 3600 ist die Minute 60 und damit ungültig.
    let (_t, d) = doc(&(format!("Datum;Uhrzeit;{head}\n") + &(0..3700).map(|y| row(y) + "\n").collect::<String>()));
    let mut b = Bench::new();
    let mut s = Surface::new(&d);
    (s.spec.x, s.spec.y) = (d.view.date_clock().unwrap(), Axis::Row);
    for k in 0..2000 {
        b.frame(vec![], Modifiers::NONE, &mut |ui| s.heatmap(ui, &d, 1_000_000));
        if k > 5 && s.covered() {
            break;
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    assert_eq!((s.counts().0, s.lost()), (3600, 100));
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
    // Ohne Haken bleibt jede Datei für sich, angehakt genügt ein Klick für beide.
    c.toggle(&two, d1.id, 2);
    assert_eq!((c.series.len(), c.targets(d1.id)), (1, vec![d1.id]));
    c.toggle(&two, d1.id, 2);
    c.update(&two);
    c.join(&two, d1.id, d2.id);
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
    // Eine dazugeholte Datei übernimmt Spalte, X-Achse und Vorverarbeitung, vorher bleibt sie unberührt.
    let steps = vec![crate::dsp::Step::MovingAvg(5)];
    c.set_steps(0, steps.clone());
    let three = [&d1, &d2, &d3];
    settle_all(&mut b, &mut c, &three);
    assert_eq!(c.series.len(), 2);
    c.join(&three, d1.id, d3.id);
    assert_eq!(c.series.len(), 3);
    assert!(c.series.iter().all(|s| s.steps == steps));
    assert_eq!(c.default_x[&d3.id], Axis::Row);
    // Ohne Haken ändert sich nur die eine Datei; beim Anhaken gleicht sie sich wieder an.
    c.leave(d2.id);
    c.set_steps(0, vec![]);
    let steps_of = |c: &Chart, d: &Document| c.series.iter().find(|s| s.doc == d.id).unwrap().steps.clone();
    assert_eq!((steps_of(&c, &d2), steps_of(&c, &d3).len()), (steps, 0));
    c.join(&three, d3.id, d2.id);
    assert!(steps_of(&c, &d2).is_empty());
    assert_eq!(c.targets(d1.id).len(), 3);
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
        let e = Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, 120.0),
            modifiers: m,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
        };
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
    c.update(&docs);
    c.join(&docs, d1.id, d2.id);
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

/// Zwei Punktreihen in einem Diagramm, die zweite mit eigenem Versatz
fn punkte(f: impl Fn(f64) -> (f64, f64)) -> String {
    (0..30).fold("X;Rot;Blau\n".into(), |s, i| {
        let (a, b) = f(i as f64);
        s + &format!("{i};{a:.4};{b:.4}\n").replace('.', ",")
    })
}

/// Bildschirmort eines Punkts im Testdiagramm
fn ort(v: [f64; 4], x: f64, y: f64) -> Pos2 {
    pos2(68.0 + ((x - v[0]) / (v[1] - v[0])) as f32 * 932.0, ((v[3] - y) / (v[3] - v[2])) as f32 * 666.2)
}

#[test]
fn einrasten_an_punkten_und_enden() {
    use super::chart::Form;
    // Streuende Werte ohne ähnliche Formen: Nur Punkte und Enden können einrasten.
    let wild = |i: f64| ((i * 12.9898).sin() * 43758.5453).rem_euclid(1.0) * 10.0;
    let (_t, d) = doc(&punkte(|i| (wild(i), 30.0 + wild(i + 100.0))));
    let mut c = Chart::default();
    let mut b = Bench::new();
    c.form = Form::Scatter;
    c.update(&[&d]);
    c.toggle(&[&d], d.id, 1);
    c.toggle(&[&d], d.id, 2);
    settle(&mut b, &mut c, &d);
    let v = c.shown_bounds();
    let (blau, rot) = (|i: f64| 30.0 + wild(i + 100.0), wild);
    // Siebter blauer Punkt auf den zwölften roten, sechs Bildpunkte daneben losgelassen
    let (from, to) = (ort(v, 7.0, blau(7.0)), ort(v, 12.0, rot(12.0)));
    b.drag(from, to + vec2(5.0, -4.0), Modifiers::SHIFT, &mut |ui| c.show(ui, &[&d], false));
    let s = &c.series[1];
    assert!((s.dx - 5.0).abs() < 1e-3 && (s.dy - (rot(12.0) - blau(7.0))).abs() < 1e-3, "{} {}", s.dx, s.dy);

    // Ohne Messpunkte als Ziel bleiben die Enden: erster auf ersten Punkt.
    c.series[1].dx = 0.0;
    c.series[1].dy = 0.0;
    c.snap.points = false;
    settle(&mut b, &mut c, &d);
    let v = c.shown_bounds();
    let by = ort(v, 0.0, rot(0.0)) - ort(v, 0.0, blau(0.0));
    let from = ort(v, 7.0, blau(7.0));
    b.drag(from, from + by + vec2(-6.0, 5.0), Modifiers::SHIFT, &mut |ui| c.show(ui, &[&d], false));
    let s = &c.series[1];
    assert!(s.dx.abs() < 1e-3 && (s.dy - (rot(0.0) - blau(0.0))).abs() < 1e-3, "{} {}", s.dx, s.dy);

    // Eine kleinere Fangweite lässt die Kurve dort liegen, wo die Maus sie ablegt.
    c.snap.reach = 4.0;
    let from = ort(v, 7.0, blau(7.0) + s.dy);
    b.drag(from, from + vec2(-6.0, 5.0), Modifiers::SHIFT, &mut |ui| c.show(ui, &[&d], false));
    assert!(c.series[1].dx.abs() > 1e-3);
}

#[test]
fn best_fit_mit_vorschau() {
    let form = |x: f64| (x * 0.4).sin() * 3.0 + (-(x - 14.0).powi(2) / 4.0).exp() * 5.0;
    let (_t, d) = doc(&punkte(|i| (form(i), form(i + 2.5) / 2.0 + 20.0)));
    let mut c = Chart::default();
    let mut b = Bench::new();
    c.update(&[&d]);
    c.toggle(&[&d], d.id, 1);
    assert!(!c.fittable());
    c.toggle(&[&d], d.id, 2);
    settle(&mut b, &mut c, &d);
    c.fit_opts.scale = true;
    let wait = |b: &mut Bench, c: &mut Chart| {
        for _ in 0..40 {
            c.update(&[&d]);
            b.frame(vec![], Modifiers::NONE, &mut |ui| {
                c.show(ui, &[&d], false);
                c.windows(ui.ctx(), &[&d]);
            });
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!c.busy());
    };
    for keep in [false, true] {
        c.open_fit();
        wait(&mut b, &mut c);
        let s = &c.series[1];
        assert!((s.dx - 2.5).abs() < 0.1 && (s.factor - 2.0).abs() < 0.1, "{} {}", s.dx, s.factor);
        // Die gezeichnete Kurve trägt den Faktor, die rohen Werte bleiben.
        let span = |i: usize| c.series[i].limits().map(|b| b[3] - b[2]).unwrap();
        assert!((span(1) / span(0) - 1.0).abs() < 0.1, "{} {}", span(1), span(0));
        c.close_fit(keep);
        wait(&mut b, &mut c);
        let s = &c.series[1];
        assert_eq!((s.dx != 0.0, s.factor != 1.0), (keep, keep));
    }
}

/// Wartet mit offenem Best-Fit-Fenster, bis alles gerechnet ist.
fn settle_fit(b: &mut Bench, c: &mut Chart, d: &Document) {
    for _ in 0..40 {
        c.update(&[d]);
        b.frame(vec![], Modifiers::NONE, &mut |ui| {
            c.show(ui, &[d], false);
            c.windows(ui.ctx(), &[d]);
        });
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!c.busy());
}

/// Zwei gleiche Verläufe, der zweite um 2,5 früher und um 20 höher. Vorn und hinten liegen sie ruhig.
fn versetzt() -> (tempfile::TempDir, Document, Bench, Chart) {
    let form = |x: f64| (-(x - 14.0).powi(2) / 9.0).exp() * 5.0;
    let (t, d) = doc(&punkte(|i| (form(i) + 3.0, form(i + 2.5) + 20.0)));
    let (mut c, mut b) = (Chart::default(), Bench::new());
    c.update(&[&d]);
    c.toggle(&[&d], d.id, 1);
    c.toggle(&[&d], d.id, 2);
    settle(&mut b, &mut c, &d);
    (t, d, b, c)
}

/// Zieht mit der rechten Maustaste einen Ausschnitt auf.
fn zoom(b: &mut Bench, c: &mut Chart, d: &Document, from: Pos2, to: Pos2) {
    let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
    let steps = [Event::PointerMoved(from), button(from, true), Event::PointerMoved(from + (to - from) / 2.0), Event::PointerMoved(to), button(to, false)];
    for e in steps {
        b.frame(vec![e], Modifiers::NONE, &mut |ui| c.show(ui, &[d], false));
    }
    settle(b, c, d);
}

#[test]
fn best_fit_behaelt_den_ausschnitt() {
    let (_t, d, mut b, mut c) = versetzt();
    let all = c.shown_bounds();
    zoom(&mut b, &mut c, &d, pos2(250.0, 60.0), pos2(700.0, 620.0));
    let view = c.shown_bounds();
    assert!(view[1] - view[0] < 0.6 * (all[1] - all[0]), "{all:?} {view:?}");
    for keep in [false, true] {
        c.open_fit();
        settle_fit(&mut b, &mut c, &d);
        assert!((c.series[1].dx - 2.5).abs() < 0.1, "{}", c.series[1].dx);
        assert_eq!(c.shown_bounds(), view, "Vorschau");
        c.close_fit(keep);
        settle(&mut b, &mut c, &d);
        assert_eq!(c.shown_bounds(), view, "nach dem Schließen, angewendet: {keep}");
    }
    c.undo_move();
    settle(&mut b, &mut c, &d);
    assert_eq!(c.shown_bounds(), view);
    // Ein Doppelklick zeigt wieder alles, und ab da folgt die Ansicht dem Best-Fit.
    for _ in 0..2 {
        b.click(pos2(500.0, 300.0), &mut |ui| c.show(ui, &[&d], false));
    }
    settle(&mut b, &mut c, &d);
    assert_eq!(c.shown_bounds(), all);
    c.open_fit();
    settle_fit(&mut b, &mut c, &d);
    let v = c.shown_bounds();
    assert!(v[3] < 10.0, "ohne eigenen Ausschnitt passt sich die Höhe an: {v:?}");
}

/// Weder Best-Fit nach Nullabgleich noch umgekehrt schiebt die Kurve von ihrer Null.
#[test]
fn best_fit_und_nullabgleich() {
    use crate::dsp::{Area, Step, ZeroRef};
    let zero = |a: f64, b: f64| vec![Step::Zero(ZeroRef::Areas(vec![Area { x: [a, b], y: None }]))];
    // Höhe des Anfangs im Diagramm
    let level = |c: &Chart, i: usize| c.drawn(i)[2];
    let (_t, d, mut b, mut c) = versetzt();
    // Der Bezug hat seine Null vorn, die andere Kurve absichtlich daneben: am Fuß der Glocke. Frei läge sie tiefer.
    c.set_steps(0, zero(0.0, 3.0));
    c.set_steps(1, zero(5.0, 7.0));
    settle(&mut b, &mut c, &d);
    let before = [level(&c, 0), level(&c, 1)];
    c.open_fit();
    settle_fit(&mut b, &mut c, &d);
    assert!((c.series[1].dx - 2.5).abs() < 0.4, "{}", c.series[1].dx);
    c.close_fit(true);
    settle(&mut b, &mut c, &d);
    assert_eq!(c.series[1].dy, 0.0);
    assert_eq!([level(&c, 0), level(&c, 1)], before);

    // Andersherum: Der Best-Fit hat die Höhe angepasst, danach kommt der Nullabgleich.
    let (_t, d, mut b, mut c) = versetzt();
    c.open_fit();
    settle_fit(&mut b, &mut c, &d);
    c.close_fit(true);
    settle(&mut b, &mut c, &d);
    assert!((c.series[1].dy + 17.0).abs() < 0.1, "{}", c.series[1].dy);
    c.set_steps(1, zero(0.0, 2.0));
    settle(&mut b, &mut c, &d);
    assert_eq!(c.series[1].dy, 0.0);
    assert!((c.series[1].dx - 2.5).abs() < 0.1, "die Lage in X bleibt");
    assert!(level(&c, 1).abs() < 0.05, "{}", level(&c, 1));
}

/// Das Fenster legt fehlende Nullabgleiche selbst an und nimmt sie beim Abbrechen wieder weg.
#[test]
fn best_fit_legt_nullabgleich_an() {
    let (_t, d, mut b, mut c) = versetzt();
    for keep in [false, true] {
        c.open_fit();
        settle_fit(&mut b, &mut c, &d);
        assert!(!b.texts.iter().any(|t| t.0 == "Anfang auf null"));
        let mut ui = |ui: &mut Ui| {
            c.show(ui, &[&d], false);
            c.windows(ui.ctx(), &[&d]);
        };
        for text in ["Nullabgleich halten", "Anfang auf null"] {
            let at = b.text(text);
            b.click(at, &mut ui);
            // Der neue Inhalt ändert die Größe des Fensters.
            (0..3).for_each(|_| b.frame(vec![], Modifiers::NONE, &mut ui));
        }
        settle_fit(&mut b, &mut c, &d);
        let dy = [c.series[0].dy, c.series[1].dy];
        assert!(c.series.iter().all(|s| s.steps.len() == 1) && dy == [0.0; 2], "{dy:?} {:?}", c.series[0].steps);
        assert!((c.series[1].dx - 2.5).abs() < 0.2, "{}", c.series[1].dx);
        c.close_fit(keep);
        settle(&mut b, &mut c, &d);
        assert!(c.series.iter().all(|s| s.steps.len() == usize::from(keep)));
        assert_eq!(c.series[1].dx != 0.0, keep);
    }
}

#[test]
fn best_fit_in_der_liste_loeschen() {
    let (_t, d, mut b, mut c) = versetzt();
    c.series[1].dx = 1.0;
    c.series[0].dy = 0.5;
    settle(&mut b, &mut c, &d);
    // Best-Fit geht vor: Von Hand Verschobenes rechnet er vom eigenen Platz aus, auch beim Bezug.
    c.open_fit();
    assert_eq!([c.series[0].dy, c.series[1].dx], [0.0; 2]);
    c.close_fit(false);
    assert_eq!([c.series[0].dy, c.series[1].dx], [0.5, 1.0], "Abbrechen holt die Verschiebung zurück");
    c.series[0].dy = 0.0;
    c.open_fit();
    settle_fit(&mut b, &mut c, &d);
    c.close_fit(true);
    settle(&mut b, &mut c, &d);
    assert!((c.series[1].dx - 2.5).abs() < 0.1);
    let draw = |b: &mut Bench, c: &mut Chart, at: Option<Pos2>| {
        let mut ui = |ui: &mut Ui| _ = c.side_panel(ui, &[&d], false);
        match at {
            Some(p) => b.click(p, &mut ui),
            None => b.frame(vec![], Modifiers::NONE, &mut ui),
        }
    };
    draw(&mut b, &mut c, None);
    let name = b.text("Blau");
    draw(&mut b, &mut c, Some(name));
    draw(&mut b, &mut c, None);
    let card = b.text("Best-Fit auf „Rot“");
    // Das Kreuz sitzt rechts außen in der Zeile.
    draw(&mut b, &mut c, Some(pos2(1000.0 - 24.0, card.y)));
    settle(&mut b, &mut c, &d);
    // Die Verschiebung von Hand war schon mit dem Best-Fit verschwunden.
    assert!(c.series[1].dx == 0.0 && c.series[1].dy == 0.0, "{} {}", c.series[1].dx, c.series[1].dy);
    draw(&mut b, &mut c, None);
    assert!(!b.texts.iter().any(|t| t.0.starts_with("Best-Fit auf")));
    // Auch das Löschen ist ein Schritt, der sich zurücknehmen lässt.
    c.undo_move();
    draw(&mut b, &mut c, None);
    assert!((c.series[1].dx - 2.5).abs() < 0.1 && b.texts.iter().any(|t| t.0.starts_with("Best-Fit auf")));
}

/// „Rückgängig“ im Menüband nimmt alle Verschiebungen auf einmal zurück, Strg+Z holt sie wieder.
#[test]
fn alle_verschiebungen_auf_einmal_zurueck() {
    let (_t, d, mut b, mut c) = versetzt();
    for k in 0..3 {
        c.series[0].dx += 1.0;
        c.series[1].dy -= f64::from(k);
        settle(&mut b, &mut c, &d);
    }
    let mut table = false;
    let at = |c: &Chart| [c.series[0].dx, c.series[0].dy, c.series[1].dx, c.series[1].dy];
    let moved = at(&c);
    let mut ui = |ui: &mut Ui| _ = ui.horizontal(|ui| c.ribbon(ui, &mut table, &[&d]));
    b.frame(vec![], Modifiers::NONE, &mut ui);
    let p = b.text("Rückgängig");
    b.click(p, &mut ui);
    settle(&mut b, &mut c, &d);
    assert_eq!(at(&c), [0.0; 4]);
    assert!(!c.displaced());
    c.undo_move();
    assert_eq!(at(&c), moved);
}

/// Wer die Kurve durch einen Filter aus dem Bild schiebt, sieht sie trotzdem weiter.
#[test]
fn ansicht_folgt_neuen_werten() {
    use crate::dsp::{Step, ZeroRef};
    let (_t, d) = doc(&(0..1000).fold(String::from("Zeit;Kraft\n"), |s, i| s + &format!("{i};{}\n", 5000.0 + (i as f64 / 50.0).sin())));
    let (mut c, mut b) = (Chart::default(), Bench::new());
    c.toggle(&[&d], d.id, 1);
    settle(&mut b, &mut c, &d);
    zoom(&mut b, &mut c, &d, pos2(300.0, 40.0), pos2(600.0, 640.0));
    let v = c.shown_bounds();
    for steps in [vec![Step::Zero(ZeroRef::Mean)], vec![]] {
        let up = if steps.is_empty() { 5000.0 } else { 0.0 };
        c.set_steps(0, steps);
        settle(&mut b, &mut c, &d);
        let w = c.shown_bounds();
        assert!((w[0] - v[0]).abs() < 1e-6 && (w[1] - v[1]).abs() < 1e-6, "{v:?} {w:?}");
        assert!(w[2] > up - 2.0 && w[3] < up + 2.0, "{w:?}");
    }
    // Glätten verschiebt nichts, also bleibt auch die Höhe stehen.
    let v = c.shown_bounds();
    c.set_steps(0, vec![Step::MovingAvg(5)]);
    settle(&mut b, &mut c, &d);
    assert_eq!(c.shown_bounds(), v);
}

#[test]
fn abgebrochenes_laden_wartet_auf_fortsetzen() {
    let (_t, d) = doc(&kurve());
    let mut c = Chart::default();
    let mut b = Bench::new();
    c.update(&[&d]);
    c.toggle(&[&d], d.id, 1);
    c.update(&[&d]);
    assert!(c.busy() && c.cancel().is_some());
    for _ in 0..5 {
        c.update(&[&d]);
    }
    assert!(!c.busy() && c.max_y(0).is_none());
    assert!(c.cancel().is_none());
    // Eine andere X-Achse rechnet wieder.
    c.set_x(&[&d], d.id, Axis::Row);
    settle(&mut b, &mut c, &d);
    assert_eq!(c.max_y(0), Some(1998.0));
}

#[test]
fn ausfuellkaestchen_ziehen_und_doppelklicken() {
    let (_t, mut d) = doc(&kurve());
    d.put_column(2, false, "Neu", "", None);
    d.set_formula(1, 2, "=B2+A2").unwrap();
    let mut st = TableState::default();
    let mut b = Bench::new();
    b.frame(vec![], Modifiers::NONE, &mut |ui| _ = table::show(ui, &mut d, &mut st));
    st.go_to((1, 2));
    b.frame(vec![], Modifiers::NONE, &mut |ui| _ = table::show(ui, &mut d, &mut st));
    let at = st.corner - vec2(2.0, 2.0);
    b.drag(at, at + vec2(0.0, 60.0), Modifiers::NONE, &mut |ui| _ = table::show(ui, &mut d, &mut st));
    d.recalc();
    let (rows, cols) = st.selection();
    assert_eq!((rows.clone(), cols), (1..4 + (rows.end - 4), 2..3));
    assert!((4..=5).contains(&rows.end), "bis {}", rows.end);
    assert_eq!((d.view.cell(3, 2).as_str(), d.view.cell(rows.end, 2).as_str()), ("6", ""));

    st.go_to((1, 2));
    for _ in 0..2 {
        b.frame(vec![], Modifiers::NONE, &mut |ui| _ = table::show(ui, &mut d, &mut st));
    }
    let at = st.corner - vec2(2.0, 2.0);
    for _ in 0..2 {
        b.click(at, &mut |ui| _ = table::show(ui, &mut d, &mut st));
    }
    d.recalc();
    assert_eq!((d.view.cell(1000, 2).as_str(), st.cursor), ("2997", (1, 2)));
}

#[test]
fn einheiten_fuer_spaltenbereiche() {
    use super::import::{Import, Profile};
    let (_t, mut d) = doc("Zeit;P1;P2;P3\n0;1;2;3\n1;2;3;4\n");
    let mut m = Import::new(&d, None, &[d.id], false);
    m.set_unit("B2:C3", "mm");
    m.set_unit("C:Z", "kN");
    let json = serde_json::to_string(&m.read_as(&d).profile(&d.detected)).unwrap();
    let units = serde_json::from_str::<Profile>(&json).unwrap().read_as(d.id).units;
    assert_eq!(units, [("P1", "mm"), ("P2", "kN"), ("P3", "kN")].map(|(a, b)| (a.to_owned(), b.to_owned())));
    let list: Vec<_> = units.into_iter().enumerate().map(|(i, u)| (d.view.col_src(i + 1), u.1)).collect();
    d.set_units(list);
    assert_eq!(((0..4).map(|c| d.view.col_unit(c)).collect::<Vec<_>>(), d.dirty()), (vec!["".into(), "mm".into(), "kN".into(), "kN".into()], false));
    // Das Fenster zeigt die festgelegten Einheiten wieder, zusammengefasst.
    assert_eq!(Import::new(&d, None, &[d.id], false).unit_list(), [("B", "mm"), ("C:D", "kN")].map(|(a, b)| (a.to_owned(), b.to_owned())));
}

#[test]
fn ungueltige_werte_im_einlesefenster() {
    use super::import::{Import, Profile};
    let (_t, mut d) = doc("Zeit;P1;P2;P3\n0;1;-999;3\n1;-999;50;4,5\n");
    let mut m = Import::new(&d, None, &[d.id], false);
    m.set_invalid("", "-999", "", "");
    m.set_invalid("C:Z", "-999; 4,5", "40", "0");
    let json = serde_json::to_string(&m.read_as(&d).profile(&d.detected)).unwrap();
    let list = serde_json::from_str::<Profile>(&json).unwrap().read_as(d.id).invalid;
    assert_eq!(list[1].1, ["P2", "P3"]);
    let cols = [(0..4).map(|c| d.view.col_src(c)).collect::<Vec<_>>(), (2..4).map(|c| d.view.col_src(c)).collect()];
    d.set_invalid(list.into_iter().zip(cols).map(|(a, b)| (a.0, b)));
    assert!(!d.dirty());
    let v = d.view.extract(&[1, 2, 3], &Default::default()).unwrap();
    assert!(v[0][1].is_nan());
    assert_eq!((v[0][0], &v[1], &v[2]), (1.0, &vec![0.0, 0.0], &vec![3.0, 0.0]));
    // Das Fenster zeigt jede Regel mit den Spalten, für die sie noch gilt.
    let t = |l: [&str; 4]| l.map(str::to_owned);
    assert_eq!(Import::new(&d, None, &[d.id], false).invalid_list(), [t(["A:B", "-999", "", ""]), t(["C:D", "-999; 4,5", "40", "0"])]);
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
    let mut m = Import::new(&d1, Some(0), &[d1.id], true);
    let mut got = None;
    let files = [&d1, &d2].map(|d| super::FileItem { id: d.id, name: d.name.clone(), same: true });
    // Das Fenster zeichnet ohne Fehler und wendet ohne Klick nichts an.
    for _ in 0..3 {
        b.frame(vec![], Modifiers::NONE, &mut |ui| got = m.ui(ui, &d1, &files));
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

#[test]
fn mittlere_maustaste_verschiebt_die_ansicht() {
    let (_t, d) = doc(&kurve());
    let mut b = Bench::new();
    let mut c = Chart::default();
    c.toggle(&[&d], d.id, 1);
    settle(&mut b, &mut c, &d);
    let v = c.shown_bounds();
    // Mit Umschalttaste ist „Kurven verschieben“ aktiv; die mittlere Taste bewegt trotzdem nur die Ansicht.
    let m = Modifiers::SHIFT;
    let mut ui = |ui: &mut Ui| c.show(ui, &[&d], false);
    let press = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Middle, pressed, modifiers: m };
    let (p, q) = (pos2(400.0, 300.0), pos2(500.0, 360.0));
    b.frame(vec![Event::PointerMoved(p)], m, &mut ui);
    b.frame(vec![press(p, true)], m, &mut ui);
    b.frame(vec![Event::PointerMoved(q)], m, &mut ui);
    b.frame(vec![press(q, false)], m, &mut ui);
    b.frame(vec![], m, &mut ui);
    let w = c.shown_bounds();
    assert!(w[0] < v[0] - 50.0 && w[3] > v[3] + 50.0, "{v:?} {w:?}");
    assert!(((w[1] - w[0]) - (v[1] - v[0])).abs() < 1e-6);
    assert_eq!((c.series[0].dx, c.series[0].dy), (0.0, 0.0));
}

#[test]
fn heatmap_bereich_wie_in_excel() {
    let mut s = String::from("Zeit;a;b;c;d\n");
    (0..40).for_each(|i| s += &format!("{i};{};{};{};{}\n", i, i * 2, i * 3, 1000));
    let (_t, d) = doc(&s);
    let mut b = Bench::new();
    let mut h = Surface::new(&d);
    h.set_range(&d, "B12:D21").unwrap();
    assert_eq!((h.spec.cols.clone(), h.range(&d)), (1..4, "B12:D21".to_owned()));
    for _ in 0..400 {
        b.frame(vec![], Modifiers::NONE, &mut |ui| h.heatmap(ui, &d, 1 << 20));
        if h.is_complete() && h.shown_max().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    for _ in 0..150 {
        b.frame(vec![], Modifiers::NONE, &mut |ui| h.heatmap(ui, &d, 1 << 20));
        std::thread::sleep(Duration::from_millis(5));
    }
    // Zeile 21 trägt i = 19; Spalte d und alle späteren Zeilen gehören nicht dazu.
    assert_eq!(h.shown_max(), Some(57.0));
    assert_eq!(h.view_rows(), (0.0, 10.0));
    h.set_range(&d, "A1:E").unwrap();
    assert_eq!(h.range(&d), "A2:E41", "der Kopf zählt nicht als Messwert");
    assert!(h.set_range(&d, "A:F").unwrap_err().contains('E') && h.set_range(&d, "A1:B1").is_err() && h.set_range(&d, "x1y").is_err());
}

#[test]
fn spaltenname_in_der_zelle_ergaenzen() {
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
        b.frame(vec![Event::Text("MAX([kra".into())], Modifiers::NONE, &mut ui);
        b.frame(vec![], Modifiers::NONE, &mut ui);
        // Das erste Enter übernimmt den Vorschlag, das zweite schließt die Eingabe ab.
        b.key(Key::Enter, Modifiers::NONE, &mut ui);
        b.frame(vec![Event::Text(")".into())], Modifiers::NONE, &mut ui);
        b.key(Key::Enter, Modifiers::NONE, &mut ui);
    }
    d.recalc();
    assert_eq!(d.cell_formula(3, 0).map(|f| f.0), Some("=MAX([Kraft])".into()));
    assert_eq!(d.view.cell(3, 0), "1998");
}

#[test]
fn knopf_oeffnet_die_spaltenliste() {
    let (_t, d) = doc(&kurve());
    let mut b = Bench::new();
    let id = egui::Id::unique("formel");
    let mut text = String::from("2*");
    let mut ui = |ui: &mut Ui| {
        ui.set_max_width(400.0);
        super::complete::formula_edit(ui, id, &mut text, 300.0, &d, true);
        if ui.add_sized([100.0, 30.0], egui::Button::new("Spalte")).clicked() {
            text.push('[');
            super::complete::focus_end(ui.ctx(), id, &text);
        }
    };
    b.frame(vec![], Modifiers::NONE, &mut ui);
    b.click(pos2(50.0, 45.0), &mut ui);
    b.frame(vec![], Modifiers::NONE, &mut ui);
    b.frame(vec![Event::Text("kraft".into())], Modifiers::NONE, &mut ui);
    b.frame(vec![], Modifiers::NONE, &mut ui);
    b.key(Key::Enter, Modifiers::NONE, &mut ui);
    b.frame(vec![], Modifiers::NONE, &mut ui);
    assert_eq!(text, "2*[Kraft]");
}

/// Punkte in zwei Dateien zugleich markieren: Rahmen, Klick, Strg, und was dann zu löschen ist
#[test]
fn punkte_markieren_und_messen() {
    use super::chart::Tool;
    let (_t, d) = doc(&(0..100).fold(String::from("Zeit;Kraft\n"), |s, i| s + &format!("{i};{}\n", i * 2)));
    let (_u, e) = doc(&(0..100).fold(String::from("Zeit;Kraft\n"), |s, i| s + &format!("{i};{}\n", i * 2 + 50)));
    let docs = [&d, &e];
    let mut b = Bench::new();
    use crate::stats::Model;
    let mut c = Chart::default();
    c.toggle(&docs, d.id, 1);
    c.toggle(&docs, e.id, 1);
    c.set_one_plot();
    settle_all(&mut b, &mut c, &docs);
    // Ohne Werkzeug wählt ein Klick die Kurve.
    let v = c.shown_bounds();
    b.click(ort(v, 50.0, 150.0), &mut |ui| c.show(ui, &docs, false));
    assert_eq!(c.selected_doc(), Some(e.id));
    b.click(ort(v, 50.0, 100.0), &mut |ui| c.show(ui, &docs, false));
    assert_eq!(c.selected_doc(), Some(d.id));

    c.measure.models = [true, true, false, false];
    c.set_tool(Some(Tool::Measure));
    let measured = |b: &mut Bench, c: &mut Chart| {
        for _ in 0..200 {
            c.update(&docs);
            b.frame(vec![], Modifiers::NONE, &mut |ui| c.show(ui, &docs, false));
            if !c.measuring() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    measured(&mut b, &mut c);
    let (s, f) = c.measured_stats(0).unwrap();
    assert_eq!((s.n, s.mean, s.min[1], s.max[1]), (100, 99.0, 0.0, 198.0), "ohne Auswahl die ganze Kurve");
    assert!((f[0].factors(0.0)[1] - 2.0).abs() < 1e-9 && f.len() == 2);
    // Ist nur die gewählte Datei angehakt, wird auch nur ihre Kurve gemessen.
    assert_eq!(c.measured_docs(e.id), vec![e.id]);
    assert_eq!(c.measured_docs(0), vec![d.id, e.id], "ohne gewählte Datei alle");
    // Grad und weitere Formen lassen sich wählen.
    c.measure.poly = true;
    c.measure.degree = 5;
    c.measure.log = true;
    assert_eq!(c.measure.chosen(), [Model::Linear, Model::Quadratic, Model::Poly(5), Model::Log]);
    c.measure.degree = 2;
    assert_eq!(c.measure.chosen(), [Model::Linear, Model::Quadratic, Model::Log], "Grad 2 gibt es schon");
    (c.measure.poly, c.measure.log) = (false, false);
    // Ein Rahmen trifft beide Kurven, die Ansicht bleibt stehen.
    b.drag(ort(v, 19.5, 30.0), ort(v, 30.5, 120.0), Modifiers::NONE, &mut |ui| c.show(ui, &docs, false));
    assert_eq!(c.shown_bounds(), v);
    measured(&mut b, &mut c);
    let at = |c: &Chart| c.marked().into_iter().map(|m| m.3.to_vec()).collect::<Vec<_>>();
    assert_eq!(at(&c), vec![(20..=30).collect::<Vec<u32>>(); 2]);
    assert_eq!(c.measured_stats(1).unwrap().0.mean, 100.0);
    // Dieselbe Auswahl gilt auch zum Löschen. Ein Klick nimmt einen Punkt heraus, der nächste wieder auf.
    c.set_tool(Some(Tool::Erase));
    b.click(ort(v, 25.0, 50.0), &mut |ui| c.show(ui, &docs, false));
    assert_eq!((at(&c)[0].len(), at(&c)[1].len()), (10, 11));
    b.click(ort(v, 70.0, 140.0), &mut |ui| c.show(ui, &docs, false));
    assert_eq!(at(&c)[0].last(), Some(&70));
    b.drag(ort(v, 19.5, 30.0), ort(v, 30.5, 120.0), Modifiers::COMMAND, &mut |ui| c.show(ui, &docs, false));
    assert_eq!(at(&c), [[70]]);
    assert_eq!(c.wish, None);
    b.key(Key::Delete, Modifiers::NONE, &mut |ui| c.show(ui, &docs, false));
    assert_eq!(c.wish, Some(super::chart::Erase::Values));
    c.clear_marks();
    assert!(c.marked().is_empty());
    assert!(c.cancel().is_some() && c.tool().is_none());
}

/// Tippen grenzt ein, Pfeiltasten wählen, Enter übernimmt.
#[test]
fn spalte_suchen() {
    let (_t, d) = doc("Zeit;Kraft Last links;Weg;Last rechts\n1;2;3;4\n2;3;4;5\n");
    let mut b = Bench::new();
    let mut got = None;
    let mut ui = |ui: &mut Ui| got = got.or(super::column_list(ui, "t", &d.view, None, &|_| true));
    b.frame(vec![], Modifiers::NONE, &mut ui);
    b.frame(vec![], Modifiers::NONE, &mut ui);
    b.frame(vec![Event::Text("last".into())], Modifiers::NONE, &mut ui);
    b.frame(vec![], Modifiers::NONE, &mut ui);
    assert!(b.texts.iter().any(|t| t.0 == "Last rechts") && !b.texts.iter().any(|t| t.0 == "Weg"));
    b.key(Key::ArrowDown, Modifiers::NONE, &mut ui);
    b.key(Key::Enter, Modifiers::NONE, &mut ui);
    assert_eq!(got, Some(3));
    assert!(super::matches("Kraft Last links", "LINKS last") && !super::matches("Weg", "last"));
}

/// Fenster halten still, lassen sich größer ziehen und geben den Platz an ihre Liste.
#[test]
fn fenster_groesser_ziehen() {
    use super::kit;
    let mut b = Bench::new();
    let (size, list) = (std::cell::Cell::new(Rect::NOTHING), std::cell::Cell::new(0.0));
    let mut ui = |ui: &mut Ui| {
        let r = kit::window(ui.ctx(), "Probe", 400.0).resizable(true).show(ui.ctx(), |ui| {
            let h = kit::stretch(ui, "liste", 120.0);
            list.set(h);
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::hover());
            ui.label("Unten");
            kit::stretched(ui, "liste", r.bottom());
        });
        size.set(r.unwrap().response.rect);
    };
    for _ in 0..6 {
        b.frame(vec![], Modifiers::NONE, &mut ui);
    }
    let first = size.get();
    assert!((400.0..440.0).contains(&first.width()) && (first.center() - pos2(500.0, 350.0)).length() < 40.0, "{first:?}");
    for _ in 0..30 {
        b.frame(vec![], Modifiers::NONE, &mut ui);
    }
    assert_eq!(size.get(), first, "Das Fenster wächst von selbst.");
    let before = list.get();
    let corner = first.max - vec2(1.0, 1.0);
    b.drag(corner, corner + vec2(150.0, 100.0), Modifiers::NONE, &mut ui);
    for _ in 0..30 {
        b.frame(vec![], Modifiers::NONE, &mut ui);
    }
    let big = size.get();
    assert!((big.width() - first.width() - 150.0).abs() < 12.0 && (big.height() - first.height() - 100.0).abs() < 12.0, "{first:?} {big:?}");
    assert!((list.get() - before - 100.0).abs() < 12.0, "{before} {}", list.get());
}

/// Eine Zeile, die nur während der Berechnung da ist, vergrößert das Fenster einmal, nicht jedes Mal.
#[test]
fn fenster_waechst_nicht_mit_jeder_berechnung() {
    use super::kit;
    let mut b = Bench::new();
    let (height, busy) = (std::cell::Cell::new(0.0), std::cell::Cell::new(false));
    let mut ui = |ui: &mut Ui| {
        let r = kit::window(ui.ctx(), "Probe", 400.0).resizable(true).show(ui.ctx(), |ui| {
            let h = kit::stretch(ui, "liste", 80.0);
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::hover());
            if busy.get() {
                ui.label("wird gerechnet …");
            }
            ui.label("Unten");
            kit::stretched(ui, "liste", r.bottom());
        });
        height.set(r.unwrap().response.rect.height());
    };
    let mut seen = vec![];
    for k in 0..12 {
        busy.set(k % 2 == 1);
        for _ in 0..6 {
            b.frame(vec![], Modifiers::NONE, &mut ui);
        }
        seen.push(height.get());
    }
    assert!(seen[11] - seen[1] < 2.0, "{seen:?}");
}

/// Die Tabelle unter dem Diagramm behält die Höhe, auf die sie gezogen wurde.
#[test]
fn tabelle_unten_behaelt_hoehe() {
    let mut b = Bench::new();
    let h = std::cell::Cell::new(0.0);
    let mut ui = |ui: &mut Ui| {
        let p = egui::Panel::bottom("u").resizable(true).default_size(220.0).min_size(100.0).frame(egui::Frame::new());
        let r = p.show(ui, |ui| ui.expand_to_include_rect(ui.max_rect()));
        h.set(r.response.rect.height());
    };
    for _ in 0..3 {
        b.frame(vec![], Modifiers::NONE, &mut ui);
    }
    let y = 700.0 - h.get();
    b.drag(pos2(500.0, y), pos2(500.0, y - 200.0), Modifiers::NONE, &mut ui);
    for _ in 0..5 {
        b.frame(vec![], Modifiers::NONE, &mut ui);
    }
    assert!((h.get() - 420.0).abs() < 8.0, "{}", h.get());
}

#[test]
fn heatmap_messen() {
    let text: String = (0..400).map(|y| (0..50).map(|x| format!("{}", x + y * 2)).collect::<Vec<_>>().join(";") + "\n").collect();
    let (_t, d) = doc(&text);
    let mut s = Surface::new(&d);
    let mut b = Bench::new();
    let mut run = |s: &mut Surface, ok: &dyn Fn(&Surface) -> bool| {
        for _ in 0..400 {
            b.frame(vec![], Modifiers::NONE, &mut |ui| s.heatmap(ui, &d, 64_000_000));
            if ok(s) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("kein Ergebnis");
    };
    run(&mut s, &|s| s.ready());
    s.measure_for_test([10.2, 100.0], [19.8, 199.5], false);
    s.measure_for_test([7.5, 33.5], [7.5, 33.5], true);
    run(&mut s, &|s| s.gauge_found(1).is_some());
    let (sums, median, min, max) = s.gauge_found(0).unwrap();
    // Spalten 10 bis 19, Zeilen 100 bis 199
    assert_eq!((sums.n, min, max), (1000.0, 210.0, 417.0));
    assert!((sums.mean() - 313.5).abs() < 1e-6 && (median - 313.5).abs() < 1.0);
    let f = sums.fit(3).unwrap();
    assert!((f.c[1] - 1.0).abs() < 1e-6 && (f.c[2] - 2.0).abs() < 1e-6 && f.r2 > 0.999999, "{f:?}");
    assert_eq!(s.gauge_found(1).unwrap().0.mean(), 7.0 + 66.0);
}

/// Ein Nullabgleich geht vor: Was von Hand verschoben war, liegt danach wieder an seinem Platz.
#[test]
fn nullabgleich_hebt_verschieben_auf() {
    use crate::dsp::{Step, ZeroRef};
    let (_t, d) = doc(&(0..200).fold(String::from("Zeit;Kraft\n"), |s, i| s + &format!("{};{}\n", i, 50 + i)));
    let mut b = Bench::new();
    let mut c = Chart::default();
    c.toggle(&[&d], d.id, 1);
    settle(&mut b, &mut c, &d);
    (c.series[0].dx, c.series[0].dy) = (30.0, -12.0);
    settle(&mut b, &mut c, &d);
    c.set_steps(0, vec![Step::Zero(ZeroRef::FirstN(1))]);
    settle(&mut b, &mut c, &d);
    assert_eq!([c.series[0].dx, c.series[0].dy], [0.0; 2]);
    assert_eq!(c.max_y(0), Some(199.0));
    // Verschieben danach bleibt, solange kein neuer Abgleich kommt.
    c.series[0].dy = 5.0;
    settle(&mut b, &mut c, &d);
    assert_eq!(c.series[0].dy, 5.0);
}
