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
    for _ in 0..200 {
        c.update(&[d]);
        b.frame(vec![], Modifiers::NONE, &mut |ui| c.show(ui, &[d], false));
        if !c.busy() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..4 {
        b.frame(vec![], Modifiers::NONE, &mut |ui| c.show(ui, &[d], false));
    }
}

#[test]
fn kurve_mit_der_maus_verschieben() {
    let (_t, d) = doc(&kurve());
    let mut b = Bench::new();
    let mut c = Chart::default();
    c.toggle(&d, 1);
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
    c.toggle(&d, 1);
    for form in [Form::Line, Form::Scatter, Form::Bar, Form::Histogram] {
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
    c.toggle(&d, 2);
    settle(&mut b, &mut c, &d);
    assert_eq!(c.default_x[&d.id], Axis::Pair(d.view.col_src(0), d.view.col_src(1)));
    let x = c.series[0].curve_x().unwrap();
    assert_eq!((x[1] - x[0], x[2] - x[1]), (1.0, 1.0));
}
