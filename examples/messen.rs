//! Misst den Datenkern: `cargo run --release --example messen -- <Datei>`

use std::time::Instant;
use tiny_csv::core::{doc::Document, grid::{self, Agg, GridSpec, Rect}, job::Progress, layout::{self, Layout}};

fn main() {
    let path = std::env::args().nth(1).expect("Datei angeben");
    let t = Instant::now();
    let lap = |name: &str, t: Instant| println!("{name:<42}{:>9.1} ms", t.elapsed().as_secs_f64() * 1e3);
    let mut d = Document::open(path.as_ref()).unwrap();
    lap("Öffnen und Format erkennen", t);
    while d.view.n_rows() < 50 && !d.ready() { std::thread::yield_now(); }
    d.view.cell(d.view.n_rows().min(40) - 1, 0);
    lap("Erste Zeilen sichtbar", t);
    d.wait_index();
    lap("Index vollständig", t);
    let v = &d.view;
    println!("  {:?}\n  {} Zeilen × {} Spalten, {:.2} GB", v.fmt, v.n_rows(), v.n_cols(), d.size as f64 / 1e9);
    let t = Instant::now();
    for r in 0..50 { v.cell(v.n_rows() * 3 / 4 + r, v.n_cols() - 1); }
    lap("Sprung zu 50 entfernten Zeilen", t);
    let p = Progress::default();
    let t = Instant::now();
    let c = v.extract(&[v.n_cols() / 2], &p).unwrap();
    lap("Eine Spalte lesen", t);
    println!("  {} Werte", c[0].len());
    if v.n_cols() < 50 { return; }
    let spec = GridSpec { valid: (-100.0, f32::INFINITY), ..layout::guess(v) };
    println!("  Z-Spalten {:?}, X {:?}, Y {:?}", spec.cols, spec.x, spec.y);
    let t = Instant::now();
    let l = std::sync::Arc::new(Layout::new(v, &spec, &p).unwrap().unwrap());
    lap("Achsen einlesen", t);
    let t = Instant::now();
    let o = grid::preview(v, &spec, &l, 1024).unwrap();
    lap("Raster: Sofortansicht", t);
    let full = o.full();
    let t = Instant::now();
    let o = grid::build(v, &spec, &l, 16_000_000, &p).unwrap();
    lap("Raster: alle Werte verdichten", t);
    println!("  {} × {} Zellen", o.nx, o.ny);
    let t = Instant::now();
    o.sample(full, 1200, 800, Agg::Mean);
    lap("Bild 1200×800 aus Übersicht", t);
    for n in [1000.0, 10_000.0, 100_000.0] {
        let t = Instant::now();
        let y0 = full.y1 * 0.3;
        o.detail(v, Rect { x0: 500.0, x1: 1500.0, y0, y1: y0 + n }, 1200, 800, Agg::Mean, &p);
        lap(&format!("Detail über {n} Zeilen"), t);
    }
}
