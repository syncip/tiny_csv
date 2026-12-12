//! Bearbeitet eine große Datei, speichert sie als Kopie und prüft das Ergebnis:
//! `cargo run --release --example gross_speichern -- <Datei> <Ziel>`

use std::time::Instant;
use tiny_csv::core::{doc::Document, job::Progress, save::{SaveOpts, save}};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut d = Document::open(a[1].as_ref()).unwrap();
    d.wait_index();
    let (n, c) = (d.view.n_rows(), d.view.n_cols());
    let lap = |name: &str, t: Instant| println!("{name:<42}{:>9.1} s", t.elapsed().as_secs_f64());

    let t = Instant::now();
    d.set_cells([(n / 2, 7, "12345.678".into())]);
    d.delete_rows(10, 5);
    lap("Zelle ändern, 5 Zeilen löschen", t);
    let t = Instant::now();
    save(&d.view, a[2].as_ref(), &SaveOpts::like(&d.view), &Progress::default()).unwrap();
    lap("Speichern (Zeilen unverändert kopieren)", t);

    let mut e = Document::open(a[2].as_ref()).unwrap();
    e.wait_index();
    assert_eq!((e.view.n_rows(), e.view.n_cols()), (n - 5, c));
    assert_eq!(e.view.cell(n / 2 - 5, 7), "12345.678");
    for k in (0..n - 5).step_by(9973) {
        let col = (k as usize * 31) % c;
        assert_eq!(e.view.cell(k, col), d.view.cell(k, col), "Zeile {k}, Spalte {col}");
    }
    println!("Ergebnis geprüft: {} Zeilen × {c} Spalten", n - 5);

    d.delete_cols(3..4);
    let t = Instant::now();
    save(&d.view, a[2].as_ref(), &SaveOpts::like(&d.view), &Progress::default()).unwrap();
    lap("Speichern ohne Spalte 4 (jede Zeile neu)", t);
}
