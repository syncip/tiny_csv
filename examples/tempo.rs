//! Misst Suche, Kennwerte, Heatmap und Speichern mit und ohne Ersetzungsregel:
//! `cargo run --release --example tempo -- <Datei> [Zeilen]`

use std::time::Instant;
use tiny_csv::core::{calc, doc::Document, grid, job::Progress, layout::{self, Layout}, save::{SaveOpts, write}, view::Rule};

fn main() {
    let mut a = std::env::args().skip(1);
    let mut d = Document::open(a.next().expect("Datei angeben").as_ref()).unwrap();
    d.wait_index();
    let rows = a.next().map_or(u64::MAX, |r| r.parse().unwrap()).min(d.view.n_rows());
    d.view.end = Some(rows);
    println!("{} Zeilen × {} Spalten", d.view.n_rows(), d.view.n_cols());
    let p = Progress::default();
    let gb = d.size as f64 / 1e9 * rows as f64 / d.view.index.rows() as f64;
    let lap = |name: &str, t: Instant| {
        let s = t.elapsed().as_secs_f64();
        println!("  {name:<38}{s:>8.2} s {:>7.1} GB/s", gb / s);
    };
    for rule in [false, true] {
        println!("{}", if rule { "Nach dem Ersetzen von -999 durch 0" } else { "Unveränderte Datei" });
        if rule {
            d.add_rule(Rule { find: "-999".into(), replace: "0".into(), whole_cell: false, match_case: false, col: None });
            d.view.end = Some(rows);
        }
        let v = &d.view;
        for needle in ["-999", "Fehlerwort", "0.0.0"] {
            let t = Instant::now();
            let hit = v.find(needle, false, (0, 0), &p);
            lap(&format!("Suche nach „{needle}“: {}", if hit.is_some() { "Treffer" } else { "nichts" }), t);
        }
        let all: Vec<usize> = (0..v.n_cols()).collect();
        let t = Instant::now();
        v.extract(&[v.n_cols() / 2], &p).unwrap();
        lap("Eine Spalte lesen", t);
        let t = Instant::now();
        v.extract(&all[4..24], &p).unwrap();
        lap("20 Spalten lesen", t);
        let t = Instant::now();
        v.fold(&all, &p, |a: &mut f64, x| if x.is_finite() { *a += x }, |a, b| *a += b).unwrap();
        lap("Alle Spalten summieren", t);
        let t = Instant::now();
        let name = &calc::Names::new(v).keys[5];
        calc::column_values(v, &format!("MEDIANFILTER([{name}];101)"), &p).unwrap().unwrap();
        lap("Gleitender Median über eine Spalte", t);
        let spec = layout::guess(v);
        let l = std::sync::Arc::new(Layout::new(v, &spec, &p).unwrap().unwrap());
        let t = Instant::now();
        grid::build(v, &spec, &l, 16_000_000, &p).unwrap();
        lap("Heatmap und 3D: alle Werte", t);
        let t = Instant::now();
        write(v, &SaveOpts::like(v), &mut std::io::sink(), &p).unwrap();
        lap("Speichern, ohne Datenträger", t);
    }
    for func in ["SUMME", "MEDIAN"] {
        let cols: Vec<usize> = (0..d.view.n_cols()).collect();
        d.add_summary(func, func, &cols).unwrap();
        d.view.end = None;
        let t = Instant::now();
        calc::run(d.view.clone(), &p).unwrap();
        lap(&format!("{func} aller Spalten als Kennwert"), t);
        d.undo();
    }
}
