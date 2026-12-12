//! Misst den Datenkern: `cargo run --release --example messen -- <Datei>`

use std::{sync::Arc, time::Instant};
use tiny_csv::core::{doc::Document, clean::{Clean, Method, Smooth}, grid::{self, Agg, GridSpec, Rect, Shot}, job::Progress, layout::{self, Layout}};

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
    // Text, der nirgends steht: Die ganze Datei wird durchsucht.
    for (name, needle, case) in [
        ("Suche ohne Treffer: Zahl", "77777.777", false),
        ("Suche ohne Treffer: Text", "Fehlerwort", false),
        ("Suche ohne Treffer: Text, Groß/klein", "Fehlerwort", true),
    ] {
        let t = Instant::now();
        assert!(v.find(needle, case, (0, 0), &p).is_none());
        lap(name, t);
    }
    let last = v.cell(v.n_rows() / 100, 2);
    let t = Instant::now();
    let hit = v.find(&last, false, (0, 0), &p);
    lap("Suche mit Treffer im ersten Hundertstel", t);
    println!("  „{last}“ in {hit:?}");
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
    for (name, method, _) in Method::ALL {
        let c = GridSpec { clean: Some(Clean { method, ..Clean::default() }), ..spec.clone() };
        let t = Instant::now();
        let k = grid::build(v, &c, &l, 16_000_000, &p).unwrap();
        lap(&format!("Alle Werte ohne Ausreißer: {name}"), t);
        println!("  {} entfernt", k.removed);
    }
    let shot = |rect, agg, steps: Vec<Smooth>| Shot { rect, w: 1200, h: 800, agg, plane: [0.0; 3], steps: Arc::new(steps) };
    for (name, s, _) in Smooth::ALL {
        let t = Instant::now();
        o.shot(&shot(full, Agg::Mean, vec![s]), None, &p);
        let a = t.elapsed();
        let (t, y0) = (Instant::now(), full.y1 * 0.3);
        let part = Rect { x0: 500.0, x1: 1500.0, y0, y1: y0 + 800.0 };
        o.shot(&shot(part, Agg::Mean, vec![s]), Some(v), &p);
        println!("{name}: ganzes Bild {:.0} ms, 800 Profile aus der Datei {:.0} ms", a.as_secs_f64() * 1e3, t.elapsed().as_secs_f64() * 1e3);
    }
    let t = Instant::now();
    o.sample(full, 1200, 800, Agg::Peak);
    lap("Bild mit größter Abweichung", t);
    let t = Instant::now();
    println!("  {:?}", o.strongest(v));
    lap("Stärkste Abweichung suchen", t);
    for n in [1000.0, 10_000.0, 100_000.0] {
        let t = Instant::now();
        let y0 = full.y1 * 0.3;
        o.detail(v, Rect { x0: 500.0, x1: 1500.0, y0, y1: y0 + n }, 1200, 800, Agg::Mean, &p);
        lap(&format!("Detail über {n} Zeilen"), t);
    }
}
