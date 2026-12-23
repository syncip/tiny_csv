use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tiny_csv::core::detect::Kind as K;
use tiny_csv::core::layout::{self, Layout};
use tiny_csv::core::view::{Axis, View as V};
use tiny_csv::core::detect::{Enc, Kind};
use tiny_csv::core::doc::Document;
use tiny_csv::core::grid::{self, Agg, GridSpec, Rect};
use tiny_csv::core::job::Progress;
use tiny_csv::core::save::{SaveOpts, save, write};
use tiny_csv::core::view::{ColSrc, Invalid, Rule, RowSrc, View};

fn open(bytes: &[u8]) -> (tempfile::TempDir, PathBuf, Document) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.csv");
    fs::write(&path, bytes).unwrap();
    let d = reopen(&path, u64::MAX);
    (dir, path, d)
}

fn reopen(path: &Path, limit: u64) -> Document {
    let mut d = Document::open_with(path, limit).unwrap();
    d.wait_index();
    d
}

fn out(v: &View, o: &SaveOpts) -> String {
    let mut b = vec![];
    write(v, o, &mut b, &Progress::default()).unwrap();
    String::from_utf8(b).unwrap()
}

fn same(v: &View) -> String {
    out(v, &SaveOpts::like(v))
}

fn rule(find: &str, replace: &str, whole: bool) -> Rule {
    Rule { find: find.into(), replace: replace.into(), whole_cell: whole, match_case: true, col: None }
}

fn messung() -> String {
    let mut s = String::from("Gerät: XY\nDatum;12.12.2026;Info\n\nZeit;Kraft;Weg\ns;kN;mm\n");
    for i in 0..500 {
        s += &format!("{},5;{},25;-{},125\n", i, i * 2, i);
    }
    s
}

#[test]
fn index_und_zellen() {
    let (_t, _p, d) = open(messung().as_bytes());
    let v = &d.view;
    assert_eq!((v.n_rows(), v.n_cols(), v.n_data_rows()), (505, 3, 500));
    assert_eq!(v.cell(0, 0), "Gerät: XY");
    assert_eq!(v.cell(5, 0), "0,5");
    assert_eq!(v.cell(504, 2), "-499,125");
    assert_eq!((v.col_name(1), v.col_unit(1)), ("Kraft".into(), "kN".into()));
    assert_eq!(v.kind(0), Kind::Number);
    let c = v.extract(&[2, 0], &Progress::default()).unwrap();
    assert_eq!((c[0][499], c[1][130]), (-499.125, 130.5));
}

#[test]
fn unveraendert_speichern_ist_bytegleich() {
    for s in [messung(), messung().replace('\n', "\r\n"), "a;b\r\n\"x;\"\"1\"\"\";  2 \r\n;;;\r\n\r\n3;4\r\n".into()] {
        let (_t, _p, d) = open(s.as_bytes());
        assert_eq!(same(&d.view), s);
    }
}

#[test]
fn grosse_zeilenzahl_stimmt() {
    // Mehrere Indexblöcke, mit und ohne Anführungszeichen und Umbruch am Dateiende.
    for quoted in [false, true] {
        for trailing in [false, true] {
            let n = 400_000;
            let mut s: String = (0..n)
                .map(|i| if quoted && i % 1000 == 7 { format!("{i};\"a\nb\";x\n") } else { format!("{i};{};x\n", i * 3) })
                .collect();
            if !trailing {
                s.pop();
            }
            let (_t, _p, d) = open(s.as_bytes());
            assert_eq!(d.view.n_rows(), n, "{quoted} {trailing}");
            for r in [0, 63, 64, 65, 1008, 123_456, n - 1] {
                assert_eq!(d.view.cell(r, 0), r.to_string());
            }
            if quoted {
                assert_eq!(d.view.cell(1007, 1), "a\nb");
            }
        }
    }
}

#[test]
fn bearbeiten_und_rueckgaengig() {
    let s = messung();
    let (_t, _p, mut d) = open(s.as_bytes());
    d.set_cells([(5, 0, "x;y".into()), (5, 0, "9,9".into()), (3, 1, "F".into()), (6, 5, "neu".into())]);
    assert_eq!((d.view.cell(5, 0), d.view.col_name(1)), ("9,9".into(), "F".into()));
    assert!(d.dirty());
    let t = same(&d.view);
    assert!(t.contains("\nZeit;F;Weg\n") && t.contains("\n9,9;0,25;-0,125\n") && t.contains("\n1,5;2,25;-1,125;;;neu\n"));

    d.insert_rows(6, 2);
    d.set_cells([(6, 1, "77".into())]);
    assert_eq!((d.view.n_rows(), d.view.cell(8, 0)), (507, "1,5".into()));
    d.delete_rows(0, 3);
    assert_eq!((d.view.fmt.header_row, d.view.fmt.unit_row, d.view.fmt.data_start), (Some(0), Some(1), 2));
    assert_eq!(d.view.cell(3, 1), "77");
    assert_eq!(d.view.extract(&[1], &Progress::default()).unwrap()[0][..4].iter().map(|v| v.is_nan()).collect::<Vec<_>>(), [
        false, false, true, false
    ]);
    d.delete_cols(0..1);
    assert_eq!((d.view.n_cols(), d.view.cell(0, 0)), (5, "F".into()));
    assert!(same(&d.view).starts_with("F;Weg\nkN;mm\n0,25;-0,125\n77;"));

    while d.can_undo() {
        d.undo();
    }
    assert!(!d.dirty());
    assert_eq!(same(&d.view), s);
    while d.can_redo() {
        d.redo();
    }
    assert!(same(&d.view).starts_with("F;Weg\nkN;mm\n0,25;-0,125\n77;"));
}

#[test]
fn berechnete_spalte_und_regeln() {
    let (_t, _p, mut d) = open(messung().as_bytes());
    let x = d.view.extract(&[0], &Progress::default()).unwrap().remove(0);
    let y: Vec<f64> = x.iter().map(|v| v * 10.0).collect();
    d.put_column(1, false, "Zehnfach", "s", Some(&y));
    assert_eq!((d.view.cell(3, 1), d.view.cell(4, 1), d.view.cell(7, 1)), ("Zehnfach".into(), "s".into(), "25".into()));
    assert_eq!(d.view.cell(1, 1), "12.12.2026", "Metadaten bleiben unberührt");
    assert_eq!(d.view.extract(&[1], &Progress::default()).unwrap()[0], y);

    d.set_cells([(5, 2, "alt".into())]);
    d.add_rule(rule("alt", "0", true));
    d.set_cells([(6, 2, "alt".into())]);
    assert_eq!((d.view.cell(5, 2), d.view.cell(6, 2)), ("0".into(), "alt".into()));
    d.add_rule(rule("25", "X", false));
    assert_eq!((d.view.cell(7, 1), d.view.cell(7, 2)), ("X".into(), "4,X".into()));
    let t = same(&d.view);
    assert!(t.starts_with("Gerät: XY\nDatum;12.12.2026;Info\n\nZeit;Zehnfach;Kraft;Weg\n"));
    assert!(t.contains("\n2,5;X;4,X;-2,1X\n"), "{}", &t[..400]);

    d.delete_rows(5, 1);
    assert_eq!(d.view.extract(&[1], &Progress::default()).unwrap()[0][0], 15.0);
}

#[test]
fn export_mit_anderem_dialekt() {
    let (_t, _p, d) = open("Text;Wert\n\"a,b\";1.234,5\nc;-2,5\nd;3\n".as_bytes());
    let mut o = SaveOpts { delim: b',', decimal: b'.', ..SaveOpts::like(&d.view) };
    assert_eq!(out(&d.view, &o), "Text,Wert\n\"a,b\",1234.5\nc,-2.5\nd,3\n");
    o.rows = Some(0..3);
    o.step = 2;
    o.cols = Some(1..2);
    assert_eq!(out(&d.view, &o), "Wert\n1234.5\n3\n");
}

#[test]
fn ansi_bleibt_ansi() {
    let s = b"Temp \xB0C;b\n1,5;2\n2,5;3\n3,5;4\n";
    let (_t, _p, mut d) = open(s);
    assert_eq!((d.view.fmt.enc, d.view.cell(0, 0)), (Enc::Cp1252, "Temp °C".into()));
    d.set_cells([(0, 1, "µm".into())]);
    let mut b = vec![];
    write(&d.view, &SaveOpts::like(&d.view), &mut b, &Progress::default()).unwrap();
    assert!(b.starts_with(b"Temp \xB0C;\xB5m\n1,5;2\n"));
}

#[test]
fn utf16_und_bom() {
    let s = "\u{feff}a;b\n1;ü\n";
    let le: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let (_t, _p, d) = open(&le);
    assert_eq!((d.view.cell(0, 0), d.view.cell(1, 1)), ("a".into(), "ü".into()));
    let (_t, _p, d) = open(s.as_bytes());
    assert_eq!(d.view.cell(0, 0), "a");
    assert_eq!(same(&d.view), s);
}

#[test]
fn leere_und_kleine_dateien() {
    for s in ["", "\n", "x", "a;b", "1\n2\n3\n"] {
        let (_t, _p, d) = open(s.as_bytes());
        let _ = (d.view.cell(0, 0), d.view.col_name(0), d.view.extract(&[0], &Progress::default()));
        let g = layout::guess(&d.view);
        if let Ok(l) = plan(&d.view, &g) {
            grid::preview(&d.view, &g, &l, 10);
            grid::build(&d.view, &g, &l, 1000, &Progress::default());
        }
    }
}

/// Das Original ist beim Speichern noch als Memory-Mapping geöffnet.
#[test]
fn ueber_geoeffnete_datei_speichern() {
    let s = messung();
    let (_t, path, _) = open(s.as_bytes());
    let mut d = reopen(&path, 0);
    d.set_cells([(5, 0, "1234,5".into())]);
    let bak = save(&d.view, &path, &SaveOpts::like(&d.view), &Progress::default()).unwrap();
    assert!(fs::read_to_string(&path).unwrap().contains("\n1234,5;0,25;"));
    assert_eq!(d.view.cell(6, 0), "1,5", "alte Ansicht bleibt lesbar");
    drop(d);
    if let Some(b) = bak {
        fs::remove_file(b).unwrap();
    }
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "keine Reste");
}

#[test]
fn suchen() {
    let (_t, _p, mut d) = open(messung().as_bytes());
    let p = Progress::default();
    assert_eq!(d.view.find("-499", true, (0, 0), &p), Some((504, 2)));
    assert_eq!(d.view.find("KRAFT", false, (0, 0), &p), Some((3, 1)));
    assert_eq!(d.view.find("KRAFT", true, (0, 0), &p), None);
    assert_eq!(d.view.find("Kraft", true, (3, 2), &p), None);
    d.set_cells([(400, 1, "Marke".into())]);
    assert_eq!(d.view.find("marke", false, (10, 0), &p), Some((400, 1)));
}

#[test]
fn raster_uebersicht_und_detail() {
    let (nx, ny) = (200usize, 1000usize);
    let f = |x: usize, y: usize| if (x, y) == (150, 777) { 500.0 } else { x as f64 * 0.5 + y as f64 * 0.25 };
    let s: String = (0..ny)
        .map(|y| (0..nx).map(|x| format!("{:.3}", f(x, y))).collect::<Vec<_>>().join(";") + "\n")
        .collect();
    let (_t, _p, d) = open(s.as_bytes());
    let spec = GridSpec::new(0..nx);
    let l = plan(&d.view, &spec).unwrap();
    let p = Progress::default();
    let o = grid::build(&d.view, &spec, &l, nx * 100, &p).unwrap();
    assert_eq!((o.nx, o.ny, o.fy), (200, 100, 10.0));
    let full = o.full();
    assert_eq!(o.sample(full, 40, 25, Agg::Max).range().unwrap().1, 500.0, "Spitze bleibt sichtbar");
    assert!(o.needs_detail(Rect { x0: 0.0, x1: 200.0, y0: 700.0, y1: 800.0 }, 200, 100));
    assert!(!o.needs_detail(full, 200, 100));

    let r = Rect { x0: 100.0, x1: 180.0, y0: 750.0, y1: 800.0 };
    let t = o.detail(&d.view, r, 400, 400, Agg::Mean, &p).unwrap();
    assert_eq!((t.w, t.h, t.rect), (80, 50, r));
    assert_eq!(t.vals[27 * 80 + 50], 500.0);
    assert_eq!(t.vals[0], f(100, 750) as f32);

    let mut scan: Vec<f32> = (0..1000).map(|i| 10.0 + (i % 7) as f32).collect();
    assert_eq!(grid::find_dropouts(&scan), None);
    scan[5] = -900.0;
    assert_eq!(grid::find_dropouts(&scan), None, "einzelner Ausreißer ist kein Ersatzwert");
    (scan[50], scan[500]) = (-900.0, -900.0);
    let (code, valid) = grid::find_dropouts(&scan).unwrap();
    assert!(code == -900.0 && valid.0 > -900.0 && valid.0 < 10.0);

    let spec = GridSpec { valid: (0.0, 400.0), ..spec };
    let o = grid::build(&d.view, &spec, &l, usize::MAX, &p).unwrap();
    let mut t = o.sample(full, 200, 1000, Agg::Mean);
    assert!(t.vals[777 * 200 + 150].is_nan(), "Aussetzer wird ungültig");
    let pl = t.plane();
    assert!((pl[1] - 0.5).abs() < 1e-3 && (pl[2] - 0.25).abs() < 1e-3, "{pl:?}");
    t.subtract(pl);
    let (a, b) = t.range().unwrap();
    assert!(a > -0.01 && b < 0.01, "{a} {b}");
}

fn plan(v: &V, s: &GridSpec) -> Result<Arc<Layout>, String> {
    Layout::new(v, s, &Progress::default()).unwrap().map(Arc::new)
}

/// Aufbau wie vom Linienscanner: Datum;Uhrzeit;Counter;Y;P0;…;P248
fn scanner(rows: usize, y: impl Fn(usize) -> f64) -> String {
    let head: Vec<String> = (0..249).map(|i| format!("P{i}")).collect();
    let mut s = format!("Datum;Uhrzeit;Counter;Y;{}\n", head.join(";"));
    for r in 0..rows {
        let t = 86390.0 + r as f64 * 0.5; // über Mitternacht
        let (day, t) = (11 + (t / 86400.0) as u32, t % 86400.0);
        s += &format!("{day}.12.2026;{:02}:{:02}:{:04.1};{r};{:.3}", (t / 3600.0) as u32, (t / 60.0) as u32 % 60, t % 60.0, y(r)).replace('.', ",").replacen(",12,", ".12.", 1);
        for i in 0..249 {
            s += &format!(";{}", r * 1000 + i);
        }
        s.push('\n');
    }
    s
}

#[test]
fn scanner_mit_y_spalte() {
    let (_t, _p, d) = open(scanner(100, |r| 5.0 + r as f64 * 0.25).as_bytes());
    let v = &d.view;
    assert_eq!((0..5).map(|c| v.kind(c)).collect::<Vec<_>>(), [K::Date, K::Clock, K::Number, K::Number, K::Number]);
    let g = layout::guess(v);
    assert_eq!((g.cols.clone(), g.x, g.y), (4..253, Axis::Row, Axis::Col(v.col_src(3))), "Z und Y werden erkannt");
    let l = plan(v, &g).unwrap();
    assert_eq!((l.size, l.step[1], l.origin[1] + 0.5 * l.step[1]), ([249.0, 100.0], 0.25, 5.0));
    let p = Progress::default();
    let o = grid::build(v, &g, &l, usize::MAX, &p).unwrap();
    let r = o.sample(o.full(), 249, 100, Agg::Mean);
    assert_eq!((r.vals[0], r.vals[42 * 249 + 7]), (0.0, 42007.0));

    // Datum und Uhrzeit zusammen als X: gedreht und über Mitternacht stetig
    let pair = v.date_clock().unwrap();
    assert_eq!(pair, Axis::Pair(v.col_src(0), v.col_src(1)));
    let t = v.axis_values(&[pair], &p).unwrap().remove(0);
    assert!(t.windows(2).all(|w| (w[1] - w[0] - 0.5).abs() < 1e-5), "{:?}", &t[18..23]);
    let g = GridSpec { x: pair, y: Axis::Row, ..g };
    let l = plan(v, &g).unwrap();
    assert_eq!(l.size, [100.0, 249.0]);
    let o = grid::build(v, &g, &l, usize::MAX, &p).unwrap();
    let full = o.sample(o.full(), 100, 249, Agg::Mean);
    assert_eq!((full.w, full.h, full.vals[7 * 100 + 42]), (100, 249, 42007.0));
    let part = o.detail(v, Rect { x0: 40.0, x1: 50.0, y0: 0.0, y1: 20.0 }, 10, 20, Agg::Mean, &p).unwrap();
    assert_eq!((part.w, part.h, part.vals[7 * 10 + 2]), (10, 20, 42007.0));
}

#[test]
fn y_spalte_ungleichmaessig_und_unsortiert() {
    // Vorwärts bis 49, dann rückwärts dazwischen; ein Stück fehlt ganz.
    let y = |r: usize| if r < 50 { r as f64 } else { 99.5 - r as f64 + if r < 60 { 100.0 } else { 0.0 } };
    let (_t, _p, d) = open(scanner(100, y).as_bytes());
    let g = layout::guess(&d.view);
    let l = plan(&d.view, &g).unwrap();
    let p = Progress::default();
    let o = grid::build(&d.view, &g, &l, usize::MAX, &p).unwrap();
    let at = |y: f64| {
        let s = (y - l.origin[1]) / l.step[1];
        o.detail(&d.view, Rect { x0: 0.0, x1: 249.0, y0: s - 0.01, y1: s + 0.01 }, 249, 1, Agg::Mean, &p).unwrap().vals[3]
    };
    for r in [0, 10, 33, 49, 55, 70, 99] {
        assert_eq!(at(y(r)), (r * 1000 + 3) as f32, "Zeile {r}");
    }
    assert!(at(100.0).is_nan(), "die Lücke bleibt leer");
}

#[test]
fn punktwolke_aus_x_y_z() {
    // Gitter 40 × 30, Y läuft schneller; ein Punkt fehlt.
    let mut s = String::from("X [mm];Y [mm];Z [µm]\n");
    for x in 0..40 {
        for y in (0..30).filter(|y| (x, *y) != (10, 10)) {
            s += &format!("{};{};{}\n", x as f64 * 0.5, 100 + y * 2, x * 100 + y);
        }
    }
    let (_t, _p, d) = open(s.replace('.', ",").as_bytes());
    let g = layout::guess(&d.view);
    assert_eq!((g.cols.clone(), g.x, g.y), (2..3, Axis::Col(d.view.col_src(0)), Axis::Col(d.view.col_src(1))));
    let l = plan(&d.view, &g).unwrap();
    assert_eq!((l.size, l.step), ([40.0, 30.0], [0.5, 2.0]));
    let o = grid::build(&d.view, &g, &l, usize::MAX, &Progress::default()).unwrap();
    let r = o.sample(o.full(), 40, 30, Agg::Mean);
    assert!(r.vals[10 * 40 + 10].is_nan(), "fehlender Punkt wird nicht erfunden");
    for (x, y) in [(0, 0), (39, 29), (5, 20)] {
        assert_eq!(r.vals[y * 40 + x], (x * 100 + y) as f32);
    }

    // Versetzte Bahnen: zwei Profile nebeneinander, Punktabstand 0,5
    let s = "X;Y;P0;P1;P2;P3;P4;P5;P6;P7\n0;0;0;1;2;3;4;5;6;7\n4;0;8;9;10;11;12;13;14;15\n0;1;0;1;2;3;4;5;6;7\n4;1;8;9;10;11;12;13;14;15\n";
    let (_t, _p, d) = open(s.as_bytes());
    let g = GridSpec { dx: 0.5, ..layout::guess(&d.view) };
    let l = plan(&d.view, &g).unwrap();
    assert_eq!(l.size, [16.0, 2.0]);
    let o = grid::build(&d.view, &g, &l, usize::MAX, &Progress::default()).unwrap();
    assert_eq!(o.sample(o.full(), 16, 2, Agg::Mean).vals[..16], std::array::from_fn::<f32, 16, _>(|i| i as f32));
}

#[test]
fn spaltentyp_festlegen() {
    let (_t, _p, mut d) = open(b"Tag;Zeit;Wert\n20261231;235959;1\n20270101;000001;2\n20270101;3;3\n");
    assert_eq!(d.view.kind(0), K::Number);
    let (a, b) = (d.view.col_src(0), d.view.col_src(1));
    let p = Progress::default();
    let t = d.view.axis_values(&[Axis::Pair(a, b)], &p).unwrap().remove(0);
    assert_eq!((t[1] - t[0], t[2] - t[1]), (2.0, 2.0), "als Datum + Uhrzeit auch ohne festgelegten Typ");
    d.set_types([(a, Some(K::Date.into())), (b, Some(K::Clock.into()))]);
    assert!(!d.dirty(), "Typen ändern die Datei nicht");
    assert_eq!(d.view.date_clock(), Some(Axis::Pair(a, b)));
    assert_eq!(d.view.axis_values(&[Axis::Col(b)], &p).unwrap()[0], [86399.0, 1.0, 3.0]);
    d.set_types([(a, None)]);
    assert_eq!(d.view.kind(0), K::Number);
}

fn rechenblatt() -> (tempfile::TempDir, Document) {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("r.csv");
    let mut s = String::from("t;a;b\nFaktor;2,5;\n");
    (0..10).for_each(|i| s += &format!("{i};{},5;{}\n", i, i * 10));
    std::fs::write(&p, s).unwrap();
    let mut d = Document::open(&p).unwrap();
    d.wait_index();
    assert_eq!(d.view.fmt.data_start, 2);
    (t, d)
}

#[test]
fn formeln_in_zellen() {
    let (_t, mut d) = rechenblatt();
    // Eine Formel hängt von einer anderen ab, unabhängig von der Reihenfolge.
    d.set_formula(1, 2, "=B2*SUMME(C4:C12)").unwrap();
    d.set_formula(2, 1, "=C2+1").unwrap();
    d.recalc();
    assert_eq!((d.view.cell(1, 2), d.view.cell(2, 1)), ("1125".into(), "1126".into()));
    d.set_cells([(1, 1, "2".into())]);
    d.recalc();
    assert_eq!((d.view.cell(1, 2), d.view.cell(2, 1)), ("900".into(), "901".into()));
    // Bezüge folgen eingefügten Zeilen und werden beim Löschen ungültig.
    d.insert_rows(5, 2);
    d.recalc();
    assert_eq!(d.cell_formula(1, 2).unwrap().0, "=B2*SUMME(C4:C14)");
    assert_eq!(d.view.cell(1, 2), "900");
    d.delete_rows(3, 1);
    d.recalc();
    assert!(d.cell_formula(1, 2).unwrap().1.unwrap().contains("gelöscht"));
    d.undo();
    d.recalc();
    assert_eq!(d.view.cell(1, 2), "900");
    // Überschreiben entfernt die Formel, Rückgängig bringt sie zurück.
    d.set_cells([(1, 2, "7".into())]);
    d.recalc();
    assert_eq!((d.cell_formula(1, 2).is_none(), d.view.cell(2, 1)), (true, "8".into()));
    d.undo();
    d.recalc();
    assert_eq!(d.view.cell(1, 2), "900");
    d.set_formula(1, 1, "=C2").unwrap();
    d.recalc();
    assert!(d.cell_formula(1, 1).unwrap().1.unwrap().contains("Zirkel"));
    for bad in ["=", "=B2+", "=[x]", "=FOO(1)", "=ZZ1", "=B99", "=SUMME(1", "=1 2", "=WENN(1;2)"] {
        assert!(d.set_formula(1, 1, bad).is_err(), "{bad}");
    }
    assert!(d.set_formula(1, 1, &format!("={}", "(".repeat(5000))).is_err());
    assert!(d.set_formula(1, 1, &format!("={}1", "2^".repeat(5000))).is_err());
}

#[test]
fn berechnete_spalten_und_kennwertzeilen() {
    let (t, mut d) = rechenblatt();
    let col = |d: &Document, c: usize| -> Vec<String> { (d.view.fmt.data_start..d.view.n_rows()).map(|r| d.view.cell(r, c)).collect() };
    d.add_formula_col(3, "c", "", "([a] - 0,5) * B2").unwrap();
    d.add_formula_col(4, "d", "", "WENN([c] > 5; [c] - VORHER([c]); 0)").unwrap();
    d.add_formula_col(5, "e", "", "max([a]; 3) + 2^-1").unwrap();
    d.recalc();
    assert_eq!(col(&d, 3)[..4], ["0", "2,5", "5", "7,5"]);
    assert_eq!(col(&d, 4)[..4], ["0", "0", "0", "2,5"]);
    assert_eq!(col(&d, 5)[2..5], ["3,5", "4", "5"]);
    d.set_cells([(1, 1, "10".into())]);
    d.recalc();
    assert_eq!(col(&d, 3)[1], "10", "Spalte folgt der geänderten Zelle");
    let at = d.add_summary("MITTELWERT", "Mittelwert", &[1, 2, 3]).unwrap();
    d.recalc();
    assert_eq!((at, d.view.fmt.data_start), (2, 3));
    let row: Vec<String> = (0..4).map(|c| d.view.cell(at, c)).collect();
    assert_eq!(row, ["Mittelwert", "5", "45", "45"]);
    assert_eq!(d.view.n_data_rows(), 10, "Kennwerte zählen nicht zu den Daten");
    d.set_formula(3, 2, "=B4*2").unwrap();
    d.fill_down(3..6, 2..3).unwrap();
    d.recalc();
    assert_eq!(d.cell_formula(5, 2).unwrap().0, "=B6*2");
    assert_eq!(col(&d, 2)[..4], ["1", "3", "5", "30"]);
    // Gespeichert werden die Ergebnisse.
    let p = t.path().join("neu.csv");
    save(&d.view, &p, &SaveOpts::like(&d.view), &Progress::default()).unwrap();
    let text = std::fs::read_to_string(&p).unwrap();
    assert!(text.contains("Mittelwert;5;"), "{text}");
    while d.can_undo() {
        d.undo();
    }
    assert!(!d.dirty() && !d.calc_pending());
}

/// 6000 Zeilen, 12 Spalten, jede zehnte Zelle der ersten Spalte ist nicht lesbar.
fn grosses_blatt() -> (tempfile::TempDir, Document) {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("g.csv");
    let mut s = (0..12).map(|c| format!("S{c}")).collect::<Vec<_>>().join(";") + "\n";
    for r in 0..6000 {
        let cell = |c: usize| if c == 0 && r % 10 == 3 { "Fehler".to_owned() } else { format!("{},5", (r * (c + 1)) % 97) };
        s += &((0..12).map(cell).collect::<Vec<_>>().join(";") + "\n");
    }
    std::fs::write(&p, s).unwrap();
    let mut d = Document::open(&p).unwrap();
    d.wait_index();
    (t, d)
}

#[test]
fn kennwerte_im_durchlauf_wie_aus_der_ganzen_spalte() {
    let (_t, mut d) = grosses_blatt();
    let cols: Vec<usize> = (0..12).collect();
    for f in ["SUMME", "MITTELWERT", "MIN", "MAX", "ANZAHL", "MEDIAN", "STABW", "SPANNE", "EFFEKTIVWERT", "STDFEHLER"] {
        let at = d.add_summary(f, f, &cols).unwrap();
        // Mit „+ 0“ ist es kein reiner Kennwert mehr und wird über die geladene Spalte gerechnet.
        for c in [0, 1, 11] {
            let want = tiny_csv::core::calc::column_values(&d.view, &format!("{f}([S{c}]) + 0"), &Progress::default()).unwrap().unwrap()[0];
            d.recalc();
            assert_eq!(d.view.cell(at, c), d.view.format_value(want), "{f} von S{c}");
        }
    }
}

#[test]
fn formel_bis_zur_letzten_zeile_ausfuellen() {
    let (_t, mut d) = grosses_blatt();
    let last = d.view.n_rows();
    let num = |d: &Document, r: u64, c: usize| d.view.cell(r, c).replace(',', ".").parse::<f64>().unwrap_or(f64::NAN);
    // In eine leere Spalte: Aus der Zellformel wird eine Spaltenformel.
    d.put_column(2, false, "Neu", "", None);
    d.set_formula(1, 2, "=B2*2+$B$3").unwrap();
    d.fill_down(1..last, 2..3).unwrap();
    d.recalc();
    assert_eq!(d.column_formula(2).unwrap().0, "=[S1]*2+$B$3");
    assert!(d.cell_formula(1, 2).is_none());
    for r in [1, 2, 4711, last - 1] {
        assert_eq!(num(&d, r, 2), num(&d, r, 1) * 2.0 + num(&d, 2, 1), "Zeile {r}");
    }
    d.undo();
    d.recalc();
    assert_eq!((d.view.cell(5000, 2).as_str(), d.cell_formula(1, 2).is_some()), ("", true));
    // Nur ein Teil der Zeilen, mit Bezug auf die Zeile darüber
    d.set_formula(3, 2, "=B4-B3").unwrap();
    d.fill_down(3..5900, 2..3).unwrap();
    d.recalc();
    assert_eq!(num(&d, 3000, 2), num(&d, 3000, 1) - num(&d, 2999, 1));
    assert!(!d.view.cell(1, 2).is_empty() && d.view.cell(2, 2).is_empty() && d.view.cell(5900, 2).is_empty() && !d.view.cell(5899, 2).is_empty());
    // Eine Spalte der Datei: Zeilen außerhalb bleiben, andere Formeln folgen der neuen Spalte.
    d.add_formula_col(13, "Folge", "", "[S3] + 1").unwrap();
    let old = d.view.cell(2, 4);
    d.set_formula(4, 4, "=B5*10").unwrap();
    d.fill_down(4..last, 4..5).unwrap();
    d.recalc();
    assert_eq!((d.view.col_name(4).as_str(), d.view.cell(2, 4)), ("S3", old));
    assert_eq!(num(&d, 4000, 4), num(&d, 4000, 1) * 10.0);
    assert_eq!(num(&d, 4000, 13), num(&d, 4000, 4) + 1.0);
    // Was nicht zeilenweise gilt, wird abgelehnt statt falsch gerechnet.
    for f in ["=C1+1", "=SUMME(B2:B5)", "=MITTELWERT(B2; D2)"] {
        d.put_column(0, false, "Z", "", None);
        d.set_formula(1, 0, f).unwrap();
        let own = f == "=C1+1";
        if own {
            d.set_formula(1, 0, "=A1+1").unwrap();
        }
        assert!(d.fill_down(1..last, 0..1).is_err(), "{f}");
        d.undo();
        d.undo();
        if own {
            d.undo();
        }
    }
    while d.can_undo() {
        d.undo();
    }
    assert!(!d.dirty());
}

#[test]
fn funktionen_fuer_messreihen() {
    let (_t, d) = grosses_blatt();
    let run = |f: &str| tiny_csv::core::calc::column_values(&d.view, f, &Progress::default()).unwrap().unwrap();
    let one = |f: &str| run(f)[0];
    let near = |a: f64, b: f64, n: &str| assert!((a - b).abs() < 1e-9 * b.abs().max(1.0), "{n}: {a} statt {b}");
    let y = run("[S1]");
    let n = y.len() as f64;
    let m = y.iter().sum::<f64>() / n;
    let mom = |k: i32| y.iter().map(|v| (v - m).powi(k)).sum::<f64>() / n;
    near(one("SCHIEFE([S1])"), mom(3) / mom(2).powf(1.5), "Schiefe");
    near(one("WOELBUNG([S1])"), mom(4) / mom(2).powi(2) - 3.0, "Wölbung");
    near(one("VARKOEFF([S1])"), one("STABW([S1]) / MITTELWERT([S1])"), "Variationskoeffizient");
    near(one("MITTELWERT(ZNORM([S1]))") + 1.0, 1.0, "Mittel der z-Werte");
    near(one("STABW(ZNORM([S1]))"), 1.0, "Streuung der z-Werte");
    near(one("BESTIMMTHEIT([S1] * 3 + 1; [S1])"), 1.0, "Bestimmtheit");
    for (f, g) in [("GLEITMIN", "MIN"), ("GLEITMAX", "MAX"), ("GLEITSTABW", "STABW")] {
        // Zeile 100 der Daten steht in Zeile 101 der Datei; die erste Spalte enthält Lücken.
        near(run(&format!("{f}([S0]; 21)"))[99], one(&format!("{g}(A91:A111)")), f);
        assert!(run(&format!("{f}([S0]; 21)"))[93].is_nan(), "{f}: Lücken bleiben");
    }
    let gaps = run("ISTLEER([S0])");
    assert_eq!((gaps.iter().sum::<f64>(), gaps[3]), (600.0, 1.0));
    let full = run("LUECKEN([S0])");
    near(full[3], (full[2] + full[4]) / 2.0, "Lücke");
    assert_eq!(one("ANZAHL(GUELTIG([S1]; 10; 20))"), y.iter().filter(|v| (10.0..=20.0).contains(*v)).count() as f64);
    assert_eq!((one("MAX(BEGRENZEN([S1]; 10; 20))"), one("MIN(BEGRENZEN([S1]; 10; 20))")), (20.0, 10.0));
    assert!(one("MAX(ABS(TRENDFREI(ZEILE * 3 + 2)))") < 1e-6);
    // Alles aus der Hilfe lässt sich rechnen.
    for (f, _) in tiny_csv::core::calc::HELP.iter().flat_map(|g| g.1) {
        let f = ["[Spalte]", "[A]", "[B]", "[X]", "[Y]"].iter().zip(["[S1]", "[S1]", "[S2]", "[S3]", "[S1]"]).fold((*f).to_owned(), |f, (a, b)| f.replace(a, b));
        let r = tiny_csv::core::calc::column_values(&d.view, &f, &Progress::default()).unwrap();
        assert!(r.is_ok(), "{f}: {r:?}");
    }
}

/// Alle Spalten als f32, wie Heatmap und 3D sie lesen
fn zeilen(v: &View) -> Vec<Vec<f32>> {
    let mut all = vec![];
    v.for_rows(v.fmt.data_start..v.n_rows(), |row, src: RowSrc, line| {
        let mut out = vec![0.0; v.n_cols()];
        v.row_f32(row, src, line, 0..v.n_cols(), &mut out);
        all.push(out);
    });
    all
}

#[test]
fn ungueltige_werte_wirken_ueberall_gleich() {
    // Zehn Spalten, damit auch der Weg für viele Spalten geprüft wird.
    let mut s = (0..10).map(|c| format!("P{c}")).collect::<Vec<_>>().join(";") + "\n";
    for r in 0..300 {
        let cell = |c: usize| match (r * 7 + c * 3) % 23 {
            0 => "-999".to_owned(),
            1 => "-999,00".to_owned(),
            2 => "NaN".to_owned(),
            3 => String::new(),
            4 => "Fehler".to_owned(),
            5 => "9999,9".to_owned(),
            k => format!("{},{}", k, r % 10),
        };
        s += &((0..10).map(cell).collect::<Vec<_>>().join(";") + "\n");
    }
    let (_t, _p, mut d) = open(s.as_bytes());
    let before = same(&d.view);
    let cols = |r: std::ops::Range<u32>| r.map(ColSrc::Orig).collect::<Vec<_>>();
    d.set_invalid([
        (Invalid { codes: vec![-999.0], max: Some(22.05), ..Default::default() }, cols(0..10)),
        (Invalid { codes: vec![-999.0, 9999.9], fill: Some(0.5), ..Default::default() }, cols(6..8)),
    ]);
    assert!(!d.dirty() && same(&d.view) == before);
    d.set_cells([(5, 1, "-999".into()), (6, 7, "x".into()), (7, 2, "3".into())]);

    let check = |d: &Document| {
        let (v, p) = (&d.view, Progress::default());
        let n = v.n_rows();
        let all: Vec<usize> = (0..v.n_cols()).collect();
        let many = v.extract(&all, &p).unwrap();
        let cells = v.cell_values(v.fmt.data_start..n, 0..v.n_cols());
        let rows = zeilen(v);
        let count = v.fold(&all, &p, |a: &mut (u64, f64), x| if x.is_finite() { *a = (a.0 + 1, a.1 + x) }, |a, b| *a = (a.0 + b.0, a.1 + b.1)).unwrap();
        for &c in &all {
            let one = &v.extract(&[c], &p).unwrap()[0];
            let ok: Vec<f64> = one.iter().copied().filter(|x| x.is_finite()).collect();
            assert_eq!(count[c].0, ok.len() as u64);
            assert!((count[c].1 - ok.iter().sum::<f64>()).abs() < 1e-6);
            for r in 0..one.len() {
                let eq = |a: f64, b: f64| a == b || a.is_nan() && b.is_nan();
                assert!(eq(one[r], many[c][r]) && eq(one[r], cells[r * all.len() + c]), "Zeile {r}, Spalte {c}");
                let z = rows[r][c] as f64;
                assert!(z.is_nan() && one[r].is_nan() || (z - one[r]).abs() < 1e-5, "Zeile {r}, Spalte {c}: {z} statt {}", one[r]);
                assert!(!(one[r] < -900.0) && !(one[r] > 9000.0));
            }
        }
        let i = |row: usize| row - v.fmt.data_start as usize;
        (many[1][i(5)], many[7][i(6)], many[2][i(7)])
    };
    let t = check(&d);
    assert!(t.0.is_nan());
    assert_eq!((t.1, t.2), (0.5, 3.0));
    // Auch mit verschobenen Spalten und Ersetzungsregeln.
    d.put_column(0, false, "Neu", "", None);
    check(&d);
    d.add_rule(rule("Fehler", "-999", true));
    check(&d);
}

#[test]
fn ungueltige_werte_und_formeln() {
    let (_t, _p, mut d) = open(b"a;b\n1;-999\n2;4\n3;;\n4;6\n");
    d.set_invalid([(Invalid { codes: vec![-999.0], max: Some(9.0), ..Default::default() }, vec![ColSrc::Orig(1)])]);
    let at = d.add_summary("SUMME", "Summe", &[1]).unwrap();
    d.recalc();
    assert_eq!(d.view.cell(at, 1), "10");
    // Das Ergebnis einer Formel liegt über der Grenze und bleibt trotzdem gültig.
    d.set_formula(4, 1, "=A4*20").unwrap();
    d.recalc();
    assert_eq!((d.view.cell(4, 1), d.view.cell(at, 1)), ("40".into(), "50".into()));
    assert!(d.view.is_invalid(2, 1, "-999", Kind::Number) && !d.view.is_invalid(4, 1, "40", Kind::Number));
    assert_eq!((d.view.cell_number(2, 1), d.view.cell_number(3, 1), d.view.cell_number(4, 1)), (None, Some(4.0), Some(40.0)));
    // Wer die Regel ändert, bekommt neue Ergebnisse; der Text in der Zelle bleibt.
    d.set_invalid([(Invalid { codes: vec![-999.0], fill: Some(1.0), ..Default::default() }, vec![ColSrc::Orig(1)])]);
    d.recalc();
    assert_eq!((d.view.cell(at, 1), d.view.cell(2, 1)), ("51".into(), "-999".into()));
}

/// Die schnellen Wege über Rohbytes müssen dasselbe liefern wie das Lesen Zelle für Zelle.
#[test]
fn schnelle_wege_stimmen_mit_den_zellen_ueberein() {
    let mut s = String::from("Info;-999;x\n\n");
    s += &(0..12).map(|c| format!("Sp{c}")).collect::<Vec<_>>().join(";");
    for r in 0..300u64 {
        s += "\n";
        let width = if r % 41 == 7 { 5 } else { 12 };
        let cell = |c: u64| match (r * 7919 + c * 104_729) % 37 {
            0 => "-999".to_owned(),
            1 => "-999,50".to_owned(),
            2 => "\"1;5\"".to_owned(),
            3 => "\"a\"\"b\"".to_owned(),
            4 => String::new(),
            5 => "Fehler".to_owned(),
            6 => "1,23456789012345678".to_owned(),
            7 => "2,5e3".to_owned(),
            k => format!("{},{}", (r + c * k) % 900, k),
        };
        s += &(0..width).map(cell).collect::<Vec<_>>().join(";");
    }
    let rules: [&[Rule]; 6] = [
        &[],
        &[Rule { match_case: false, ..rule("-999", "0", false) }],
        &[rule("-999", "7", true), rule("7", "fehler 8", true)],
        &[rule("", "3,5", true)],
        &[rule("a\"b", "4", false), Rule { match_case: false, ..rule("fehler", "-1", true) }],
        &[Rule { col: Some(ColSrc::Orig(3)), ..rule("5", "6", false) }],
    ];
    let p = Progress::default();
    for (k, rules) in rules.iter().enumerate() {
        for step in 0..4 {
            let (_t, _p, mut d) = open(s.as_bytes());
            rules.iter().for_each(|r| d.add_rule(r.clone()));
            if step > 0 {
                d.set_cells([(20, 4, "-999".into()), (21, 2, "77,5".into())]);
            }
            if step > 1 {
                d.put_column(2, false, "neu", "", Some(&(0..300).map(|i| i as f64).collect::<Vec<_>>()));
                d.delete_cols(5..6);
                d.insert_rows(30, 2);
            }
            if step > 2 {
                d.set_invalid([(Invalid { min: Some(-500.0), ..Default::default() }, vec![ColSrc::Orig(0), ColSrc::Orig(7)])]);
            }
            let v = &d.view;
            let (n, w, at) = (v.n_rows(), v.n_cols(), v.fmt.data_start);
            let what = format!("Regel {k}, Schritt {step}");
            // Werte
            let want = |c: usize| -> Vec<f64> { v.extract(&[c], &p).unwrap().remove(0) };
            let cols: Vec<usize> = (0..w).collect();
            let all = v.extract(&cols, &p).unwrap();
            let bits = |v: &[f64]| v.iter().map(|x| if x.is_nan() { u64::MAX } else { x.to_bits() }).collect::<Vec<_>>();
            for c in 0..w {
                assert_eq!(bits(&all[c]), bits(&want(c)), "{what}, Spalte {c}");
                if step < 3 {
                    for (i, x) in all[c].iter().enumerate() {
                        assert_eq!(v.cell_number(at + i as u64, c), Some(*x).filter(|x| x.is_finite()), "{what}, Zelle {i}/{c}");
                    }
                }
            }
            let sums = v.fold(&cols, &p, |a: &mut Vec<f64>, x| a.push(x), |a, b| a.extend(b)).unwrap();
            assert!(sums.iter().zip(&all).all(|(a, b)| bits(a) == bits(b)), "{what}");
            let mut line = vec![0f32; w - 1];
            v.for_rows(at..n, |row, src, l| {
                v.row_f32(row, src, l, 1..w, &mut line);
                for (c, x) in line.iter().enumerate() {
                    let y = all[c + 1][(row - at) as usize] as f32;
                    assert!(*x == y || x.is_nan() && y.is_nan(), "{what}, Zeile {row}, Spalte {}: {x} statt {y}", c + 1);
                }
            });
            // Den eigenen Text einzusetzen ändert nichts, gleich in welcher Reihenfolge die Zellen kommen.
            let by_row: Vec<_> = (0..n).flat_map(|r| (0..w).map(move |c| (r, c))).collect();
            let by_col: Vec<_> = (0..w).rev().flat_map(|c| (0..n).map(move |r| (r, c))).collect();
            let back: Vec<_> = by_row.iter().rev().copied().collect();
            let mut same_text = Document::open(&_p).unwrap();
            same_text.wait_index();
            same_text.view = v.clone();
            for order in [by_row, by_col, back] {
                let rev = same_text.revision;
                same_text.set_cells(order.into_iter().map(|(r, c)| (r, c, v.cell(r, c))));
                assert_eq!(same_text.revision, rev, "{what}");
            }
            // Suche
            for needle in ["-999", "fehler", "FEHLER 8", "0", "77,5", "a\"b", "1;5", "3,5", "gibt es nicht", "neu"] {
                for case in [false, true] {
                    for from in [(0, 0), (20, 3), (150, 5)] {
                        let hit = |t: String| if case { t.contains(needle) } else { t.to_lowercase().contains(&needle.to_lowercase()) };
                        let want = (from.0..n).flat_map(|r| (if r == from.0 { from.1 } else { 0 }..w).map(move |c| (r, c))).find(|&(r, c)| hit(v.cell(r, c)));
                        assert_eq!(v.find(needle, case, from, &p), want, "{what}, „{needle}“ ab {from:?}");
                    }
                }
            }
            // Speichern: neu geöffnet steht in jeder Zelle derselbe Text
            let (_t2, _p2, d2) = open(same(v).as_bytes());
            for r in 0..n {
                for c in 0..w {
                    assert_eq!(d2.view.cell(r, c), v.cell(r, c), "{what}, gespeichert {r}/{c}");
                }
            }
        }
    }
}

/// Bei breiten Zeilen liegen die gespeicherten Zeilenanfänge dichter; jede Zeile muss trotzdem stimmen.
#[test]
fn zeilenindex_bei_jeder_breite() {
    for width in [1usize, 12, 40, 300, 3000] {
        for quoted in [false, true] {
            let rows = (6_000_000 / (width * 6)).clamp(200, 60_000);
            let mut s = String::new();
            for r in 0..rows {
                let first = if quoted { format!("\"{r}\nx\"") } else { r.to_string() };
                s += &first;
                (1..width).for_each(|c| s += &format!(";{}", (r + c) % 1000));
                s += "\n";
            }
            let (_t, _p, d) = open(s.as_bytes());
            let v = &d.view;
            assert_eq!(v.n_rows(), rows as u64, "Breite {width}, {quoted}");
            for k in 0..500 {
                let r = (k * 7919 + 63) % rows;
                let want = if quoted { format!("{r}\nx") } else { r.to_string() };
                assert_eq!(v.cell(r as u64, 0), want, "Breite {width}");
            }
            assert_eq!(v.orig_start(rows as u64), s.len());
        }
    }
}
