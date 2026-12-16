//! Andere Dateitypen. Die Vorlagen in `tests/daten` hat MATLAB mit `erzeugen.m` geschrieben.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tiny_csv::core::detect::Kind as K;
use tiny_csv::core::doc::Document;
use tiny_csv::core::job::Progress;
use tiny_csv::core::source::binary::{Field, Layout, Ty};
use tiny_csv::core::source::table::Num;
use tiny_csv::core::source::{Kind, Origin, Part, Probe, arrange, open_with, probe, sniff};

fn file(n: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/daten").join(n)
}

fn load(p: &Path, o: &Origin, limit: u64) -> Document {
    let mut d = open_with(p, o, limit, &Progress::default()).unwrap();
    d.wait_index();
    d
}

fn direct(p: &Path) -> Document {
    match probe(p, &Progress::default()).unwrap() {
        Probe::Ready(o) => load(p, &o, 1 << 30),
        _ => panic!("Rückfrage statt direktem Öffnen"),
    }
}

fn parts(p: &Path) -> (Kind, Vec<Part>) {
    match probe(p, &Progress::default()).unwrap() {
        Probe::Choose(k, l) => (k, l),
        _ => panic!("keine Auswahl"),
    }
}

fn pick(p: &Path, names: &[&str]) -> Document {
    let (k, l) = parts(p);
    let l: Vec<Part> = l.into_iter().filter(|q| names.contains(&q.name.as_str())).collect();
    assert_eq!(l.len(), names.len(), "{names:?}");
    let o = arrange(k, &l, false);
    assert_eq!(o.len(), 1);
    load(p, &o[0], 1 << 30)
}

fn heads(d: &Document) -> Vec<String> {
    (0..d.view.n_cols()).map(|c| d.view.cell(0, c).to_string()).collect()
}

fn num(d: &Document, r: u64, c: usize) -> f64 {
    d.view.cell(r + 1, c).replace(',', ".").parse().unwrap_or_else(|_| panic!("{:?}", d.view.cell(r + 1, c)))
}

#[test]
fn matlab_alle_versionen() {
    let want: Vec<Vec<f64>> = fs::read_to_string(file("erwartet_Z.csv")).unwrap().lines().map(|l| l.split(';').map(|v| v.parse().unwrap()).collect()).collect();
    for n in ["v6.mat", "v7.mat", "v73.mat"] {
        let p = file(n);
        let (_, l) = parts(&p);
        let bad: Vec<&str> = l.iter().filter(|p| p.problem.is_some()).map(|p| p.name.as_str()).collect();
        assert_eq!(bad.len(), 3, "{n}: {bad:?}");
        assert!(["leer", "T", "txt"].iter().all(|b| bad.contains(b)), "{n}: {bad:?}");
        let table = l.iter().find(|p| p.name == "T").unwrap();
        assert!(table.problem.as_ref().unwrap().contains("table"), "{n}: {:?}", table.problem);

        // Gleich lange Variablen stehen nebeneinander, Zeilenvektoren werden zu Spalten.
        let d = pick(&p, &["t", "Kraft", "Zaehler", "Z", "ok", "s.zeit", "s.kanal.werte"]);
        let h = heads(&d);
        assert_eq!((h.len(), d.view.n_data_rows()), (12, 100), "{n}: {h:?}");
        let col = |s: &str| h.iter().position(|x| x == s).unwrap_or_else(|| panic!("{n}: {s} fehlt in {h:?}"));
        for (r, w) in want.iter().enumerate() {
            let r64 = r as u64;
            for (c, w) in w.iter().enumerate() {
                assert!((num(&d, r64, col(&format!("Z_{}", c + 1))) - w).abs() < 1e-12, "{n}");
            }
            assert_eq!(num(&d, r64, col("t")), r as f64 / 1000.0);
            assert_eq!(num(&d, r64, col("Zaehler")), r as f64 + 1.0);
            assert_eq!(num(&d, r64, col("s.kanal.werte")), (r as f64 + 1.0) * 7.0);
            let kraft = num(&d, r64, col("Kraft"));
            assert!((kraft - ((r as f64 / 1000.0) * 50.0).sin() * 12.5).abs() < 1e-5, "{n}: {kraft}");
            assert_eq!(num(&d, r64, col("ok")), (kraft > 0.0) as u8 as f64);
        }
        assert!((0..12).all(|c| d.view.kind(c) == K::Number));

        let one = |v: &str| pick(&p, &[v]);
        let row = |d: &Document, r: u64| (0..d.view.n_cols()).map(|c| d.view.cell(r, c).to_string()).collect::<Vec<_>>().join(";");
        assert_eq!(row(&one("klein"), 1), "16;2;3;13", "{n}");
        assert_eq!(row(&one("name"), 1), "Prüfstand 3", "{n}");
        assert_eq!((row(&one("liste{2}"), 1), row(&one("liste{3}"), 3)), ("abc".into(), "3".into()), "{n}");
        assert_eq!((row(&one("m.a{1}"), 1), row(&one("m.a{2}"), 2)), ("1".into(), "3".into()), "{n}");
        assert_eq!((row(&one("k"), 0), row(&one("k"), 3)), ("k_real;k_imag".into(), "3;6".into()), "{n}");
        let w = one("wuerfel");
        assert_eq!((w.view.n_cols(), row(&w, 2)), (12, "2;4;6;8;10;12;14;16;18;20;22;24".into()), "{n}");
        let sp = one("sp");
        assert_eq!([1, 2, 3].map(|r| row(&sp, r)), ["0;5;0", "0;0;0", "7;0;0"].map(String::from), "{n}");
        assert_eq!(row(&one("gross"), 1), "18446744073709551615", "{n}");
        assert_eq!(row(&one("s.kanal.einheit"), 1), "N", "{n}");
    }
    // Version 4 kennt nur Matrizen und erkennt man an der Endung.
    let d = pick(&file("v4.mat"), &["x"]);
    assert_eq!((d.view.n_cols(), d.view.n_data_rows()), (2, 100));
    assert!((num(&d, 99, 1) - want[99][1]).abs() < 1e-12);
    assert!(d.name.contains("v4.mat · x"));
}

#[test]
fn auswahl_verteilt_sich_auf_tabellen() {
    let (k, l) = parts(&file("v7.mat"));
    let want = ["t", "Kraft", "klein", "k"];
    let l: Vec<Part> = l.into_iter().filter(|p| want.contains(&p.name.as_str())).collect();
    assert_eq!(arrange(k, &l, false).len(), 3, "t und Kraft sind gleich lang");
    assert_eq!(arrange(k, &l, true).len(), 4);
}

#[test]
fn hdf5_ohne_matlab() {
    let d = direct(&file("frei.h5"));
    assert_eq!((d.view.n_cols(), d.view.n_data_rows()), (5, 1000));
    assert_eq!(heads(&d)[4], "gruppe/werte_5");
    for (r, c) in [(0, 0), (0, 4), (999, 4), (457, 2)] {
        assert_eq!(num(&d, r, c), (r * 5 + c as u64 + 1) as f64);
    }
}

#[test]
fn parquet_mit_luecken_und_zeit() {
    for n in ["snappy.parquet", "gzip.parquet", "brotli.parquet"] {
        let d = direct(&file(n));
        assert_eq!(heads(&d), ["Zeit", "t", "Kraft", "Ganz", "ok", "Text", "Luecke"], "{n}");
        assert_eq!(d.view.n_data_rows(), 100);
        assert_eq!((d.view.kind(0), d.view.kind(1), d.view.kind(5)), (K::Time, K::Number, K::Text));
        assert_eq!((d.view.cell(1, 0).as_ref(), d.view.cell(2, 0).as_ref()), ("2026-03-01 12:00:00", "2026-03-01 12:00:00.001"));
        assert_eq!((d.view.cell(1, 5).as_ref(), d.view.cell(3, 5).as_ref()), ("a;b", ""));
        assert_eq!((num(&d, 99, 1), num(&d, 99, 3)), (0.099, 100.0));
        assert!(["", "NaN"].contains(&d.view.cell(5, 6).as_ref()));
    }
}

#[test]
fn excel_blaetter() {
    let p = file("mappe.xlsx");
    assert_eq!(sniff(&p).unwrap(), Kind::Excel);
    let d = pick(&p, &["Messung"]);
    assert_eq!(heads(&d), ["Zeit", "t", "Kraft", "Ganz", "ok", "Text", "Luecke"]);
    assert_eq!((d.view.n_data_rows(), d.view.kind(0), d.view.kind(2)), (100, K::Time, K::Number));
    assert!(d.view.cell(1, 0).starts_with("2026-03-01"), "{}", d.view.cell(1, 0));
    assert_eq!((d.view.cell(1, 5).as_ref(), num(&d, 99, 1)), ("a;b", 0.099));
    let d = pick(&p, &["Klein"]);
    assert_eq!((heads(&d)[0].as_str(), num(&d, 0, 0), num(&d, 3, 3)), ("klein_1", 16.0, 1.0));
}

fn csv() -> String {
    (0..5000).fold("Zeit;Kraft [kN]\n".into(), |s: String, i| s + &format!("{i},5;{}\n", i * 2))
}

#[test]
fn gepackte_csv() {
    let t = tempfile::tempdir().unwrap();
    let text = csv();
    let check = |d: &Document| {
        assert_eq!((d.view.n_data_rows(), d.view.cell(5000, 0).as_ref(), d.view.cell(5000, 1).as_ref()), (5000, "4999,5", "9998"));
        assert!(!d.dirty() && d.origin.is_some());
    };
    let gz = t.path().join("a.csv.gz");
    let mut w = flate2::write::GzEncoder::new(fs::File::create(&gz).unwrap(), Default::default());
    w.write_all(text.as_bytes()).unwrap();
    w.finish().unwrap();
    check(&direct(&gz));
    // Große Tabellen liegen in einer Datei, die mit dem Dokument verschwindet.
    let Probe::Ready(o) = probe(&gz, &Progress::default()).unwrap() else { panic!() };
    check(&load(&gz, &o, 1000));

    let zst = t.path().join("a.csv.zst");
    let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect();
    fs::write(&zst, zstd::encode_all(&utf16[..], 3).unwrap()).unwrap();
    check(&direct(&zst));

    let zip = t.path().join("a.zip");
    let mut z = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
    for n in ["messung/eins.csv", "messung/zwei.csv"] {
        z.start_file(n, zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(text.as_bytes()).unwrap();
    }
    z.finish().unwrap();
    let (k, l) = parts(&zip);
    assert_eq!((k, l.len(), arrange(k, &l, false).len()), (Kind::Zip, 2, 2));
    check(&pick(&zip, &["messung/zwei.csv"]));

    // Abgebrochen oder abgeschnitten ergibt eine Meldung, keine halbe Tabelle.
    let half = fs::read(&gz).unwrap();
    fs::write(&gz, &half[..half.len() / 2]).unwrap();
    assert!(open_with(&gz, &o, 1 << 20, &Progress::default()).is_err());
    let stop = Progress::default();
    stop.cancel();
    assert_eq!(open_with(&zst, &o, 1 << 20, &stop).err().as_deref(), Some("Abgebrochen"));
}

#[test]
fn binaerdatei_nach_aufbau() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("lauf.bin");
    let mut b = vec![0xAB; 16];
    for i in 0..3000i32 {
        b.extend((i as f64 * 0.5).to_le_bytes());
        b.extend((i as i16 - 1500).to_le_bytes());
    }
    fs::write(&p, &b).unwrap();
    assert!(matches!(probe(&p, &Progress::default()).unwrap(), Probe::Layout));
    let f = |n: &str, ty, factor| Field { name: n.into(), ty: Ty::Num(ty), factor, ..Default::default() };
    let l = Layout { skip: 16, rate: 1000.0, fields: vec![f("Weg", Num::F64, 1.0), f("Kraft", Num::I16, 0.01)], ..Default::default() };
    for limit in [100, 1 << 20] {
        let d = load(&p, &Origin::Binary(l.clone()), limit);
        assert_eq!((heads(&d).join(";"), d.view.n_data_rows()), ("Zeit [s];Weg;Kraft".into(), 3000));
        assert_eq!((num(&d, 2999, 0), num(&d, 2999, 1), num(&d, 2999, 2)), (2.999, 1499.5, 14.99));
    }
    let json = serde_json::to_string(&l).unwrap();
    assert_eq!(serde_json::from_str::<Layout>(&json).unwrap(), l);
}

/// Beschädigte Dateien dürfen das Programm nicht zum Absturz bringen.
#[test]
fn beschaedigte_dateien() {
    let t = tempfile::tempdir().unwrap();
    for n in ["v4.mat", "v6.mat", "v7.mat", "v73.mat", "snappy.parquet", "mappe.xlsx", "frei.h5"] {
        let good = fs::read(file(n)).unwrap();
        let mut seed = 5u64;
        for k in 0..60 {
            let mut b = good.clone();
            let mut next = || {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 33) as usize
            };
            if k % 3 == 0 {
                b.truncate(next() % good.len());
            }
            for _ in 0..1 + k % 4 {
                let at = next() % b.len().max(1);
                if let Some(v) = b.get_mut(at) {
                    *v = next() as u8;
                }
            }
            let p = t.path().join(format!("{k}_{n}"));
            fs::write(&p, &b).unwrap();
            let origins = match probe(&p, &Progress::default()) {
                Ok(Probe::Ready(o)) => vec![o],
                Ok(Probe::Choose(k, l)) => arrange(k, &l.into_iter().filter(|p| p.problem.is_none()).collect::<Vec<_>>(), false),
                _ => vec![],
            };
            for o in origins {
                let _ = open_with(&p, &o, 1 << 20, &Progress::default());
            }
        }
    }
}

/// Nur von Hand: `GROSS=<Ordner> cargo test --release --test formate gross -- --ignored --nocapture`
#[test]
#[ignore = "braucht große Vorlagen"]
fn gross() {
    let dir = PathBuf::from(std::env::var("GROSS").unwrap());
    let mut sums = vec![];
    for n in ["gross.parquet", "gross7.mat", "gross73.mat"] {
        let t = std::time::Instant::now();
        let d = direct(&dir.join(n));
        println!("{n}: {:?}, {} MB", t.elapsed(), d.size >> 20);
        assert_eq!((d.view.n_cols(), d.view.n_data_rows()), (200, 200_000));
        sums.push([0u64, 99_999, 199_999].map(|r| [0, 57, 199].map(|c| d.view.cell(r + 1, c).to_string())));
    }
    assert!(sums.windows(2).all(|w| w[0] == w[1]), "{sums:?}");
}

/// Öffnet eine Datei, auch wenn sie mehrere Teile hat.
fn any(p: &Path) -> Document {
    match probe(p, &Progress::default()).unwrap() {
        Probe::Ready(o) => load(p, &o, 1 << 30),
        Probe::Choose(k, l) => load(p, &arrange(k, &l, false)[0], 1 << 30),
        _ => panic!("nicht lesbar"),
    }
}

#[test]
fn export_nach_parquet_und_excel() {
    use tiny_csv::core::save::{Out, SaveOpts, save};
    let d = direct(&file("snappy.parquet"));
    let t = tempfile::tempdir().unwrap();
    for out in [Out::Parquet, Out::Xlsx] {
        let p = t.path().join(format!("aus.{}", out.ext()));
        let o = SaveOpts { out, ..SaveOpts::like(&d.view) };
        save(&d.view, &p, &o, &Progress::default()).unwrap();
        let e = any(&p);
        assert_eq!(heads(&e), heads(&d), "{out:?}");
        assert_eq!(e.view.n_data_rows(), 100, "{out:?}");
        assert_eq!((e.view.kind(0), e.view.kind(1), e.view.kind(5)), (K::Time, K::Number, K::Text), "{out:?}");
        assert!(e.view.cell(2, 0).starts_with("2026-03-01"), "{out:?} {}", e.view.cell(2, 0));
        assert_eq!((num(&e, 99, 1), num(&e, 99, 3)), (0.099, 100.0), "{out:?}");
        assert_eq!((e.view.cell(1, 5).as_ref(), e.view.cell(3, 5).as_ref()), ("a;b", ""), "{out:?}");
        assert!(["", "NaN"].contains(&e.view.cell(5, 6).as_ref()), "{out:?}");
    }
    // Ausschnitt und Ausdünnen gelten auch hier.
    let p = t.path().join("teil.parquet");
    let o = SaveOpts { out: Out::Parquet, rows: Some(10..30), step: 5, cols: Some(1..3), ..SaveOpts::like(&d.view) };
    save(&d.view, &p, &o, &Progress::default()).unwrap();
    let e = any(&p);
    assert_eq!((heads(&e), e.view.n_data_rows()), (vec!["t".to_owned(), "Kraft".to_owned()], 4));
    assert_eq!(num(&e, 1, 0), num(&d, 15, 1));
}
