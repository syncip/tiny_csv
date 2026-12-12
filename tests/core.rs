use std::fs;
use std::path::{Path, PathBuf};
use tiny_csv::core::detect::{Enc, Kind};
use tiny_csv::core::doc::Document;
use tiny_csv::core::grid::{self, Agg, GridSpec, Rect};
use tiny_csv::core::job::Progress;
use tiny_csv::core::save::{SaveOpts, save, write};
use tiny_csv::core::view::{Rule, View};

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
        let g = GridSpec { cols: 0..d.view.n_cols(), valid: (f32::NEG_INFINITY, f32::INFINITY) };
        grid::preview(&d.view, &g, 10);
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
    let spec = GridSpec { cols: 0..nx, valid: (f32::NEG_INFINITY, f32::INFINITY) };
    let p = Progress::default();
    let o = grid::build(&d.view, &spec, nx * 100, &p).unwrap();
    assert_eq!((o.nx, o.ny, o.fy), (200, 100, 10.0));
    let full = o.full(&d.view, &spec);
    assert_eq!(o.sample(full, 40, 25, Agg::Max).range().unwrap().1, 500.0, "Spitze bleibt sichtbar");
    assert!(o.needs_detail(Rect { x0: 0.0, x1: 200.0, y0: 700.0, y1: 800.0 }, 200, 100));
    assert!(!o.needs_detail(full, 200, 100));

    let r = Rect { x0: 100.0, x1: 180.0, y0: 750.0, y1: 800.0 };
    let t = grid::detail(&d.view, &spec, r, 400, 400, Agg::Mean, &p).unwrap();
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
    let o = grid::build(&d.view, &spec, usize::MAX, &p).unwrap();
    let mut t = o.sample(full, 200, 1000, Agg::Mean);
    assert!(t.vals[777 * 200 + 150].is_nan(), "Aussetzer wird ungültig");
    let pl = t.plane();
    assert!((pl[1] - 0.5).abs() < 1e-3 && (pl[2] - 0.25).abs() < 1e-3, "{pl:?}");
    t.subtract(pl);
    let (a, b) = t.range().unwrap();
    assert!(a > -0.01 && b < 0.01, "{a} {b}");
}
