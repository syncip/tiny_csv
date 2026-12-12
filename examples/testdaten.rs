//! Erzeugt synthetische Messdateien: `cargo run --release --example testdaten -- <Ordner> [Scannerzeilen]`

use rayon::prelude::*;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufWriter, Write};

fn noise(a: u64) -> f64 {
    let mut z = a.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (z ^ (z >> 31)) as f64 / u64::MAX as f64 - 0.5
}

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let dir = std::path::Path::new(args.get(1).map_or("testdaten", |s| s));
    let rows: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(20_000);
    std::fs::create_dir_all(dir)?;

    // Zwei Kraftmessungen mit deutschem Zahlenformat, Metadaten und versetztem Start
    for (k, shift) in [(1, 0.0), (2, 0.83)] {
        let mut s = format!("Prüfstand;Zugprüfung\nProbe;P-{k}\nAbtastrate;1000;Hz\n\nZeit;Kraft;Weg;Temperatur;Zähler;Zeitstempel\ns;kN;mm;°C;;\n");
        for i in 0..30_000u64 {
            let t = i as f64 / 1000.0;
            let u = (t - 5.0 - shift).max(0.0);
            let kraft = 40.0 * (1.0 - (-u / 4.0).exp()) * (if u > 17.0 { 0.1 } else { 1.0 }) + shift * 2.0
                + 0.6 * (314.16 * t).sin() + noise(i * 2 + k) * 0.8;
            let _ = writeln!(
                s, "{};{};{};{};{i};12.12.2026 08:{:02}:{:02},{:03}",
                format!("{t:.3}").replace('.', ","), format!("{kraft:.4}").replace('.', ","),
                format!("{:.4}", u * 0.35 + noise(i) * 0.01).replace('.', ","),
                format!("{:.2}", 23.0 + t * 0.02 + noise(i + 7) * 0.1).replace('.', ","),
                i / 60_000, i / 1000 % 60, i % 1000
            );
        }
        std::fs::write(dir.join(format!("Zugversuch_{k}.csv")), s)?;
    }

    // Linienscanner: Zeile = Profil. Einmal nur Z-Werte, einmal mit Datum, Uhrzeit, Zähler und Weggeber Y.
    scanner(&dir.join(format!("Scanner_2050x{rows}.csv")), rows, 2050, false)?;
    scanner(&dir.join(format!("Scanner_mit_Y_{rows}.csv")), rows, 2049, true)
}

/// Oberfläche mit Kratzer, Nuten, Kuppel und Aussetzern (-999)
fn scanner(path: &std::path::Path, rows: usize, cols: usize, axes: bool) -> std::io::Result<()> {
    let mut w = BufWriter::with_capacity(8 << 20, File::create(path)?);
    if axes {
        let names: Vec<String> = (0..cols).map(|i| format!("P{i}")).collect();
        writeln!(w, "Datum;Uhrzeit;Counter;Y;{}", names.join(";"))?;
    }
    for block in (0..rows).step_by(2048) {
        let parts: Vec<String> = (block..(block + 2048).min(rows))
            .into_par_iter()
            .map(|y| {
                let mut s = String::with_capacity(cols * 8);
                let mut v = y as f64 / rows as f64;
                if axes {
                    // Ungleichmäßiger Vorschub: am Anfang langsam, am Ende schnell
                    let t = y as f64 * 0.01;
                    let (sec, day) = (86_000.0 + t, 12 + ((86_000.0 + t) / 86_400.0) as u32);
                    let sec = sec % 86_400.0;
                    let (h, m) = ((sec / 3600.0) as u32, (sec / 60.0) as u32 % 60);
                    v = 0.3 * v + 0.7 * v * v;
                    let _ = write!(s, "{day}.12.2026;{h:02}:{m:02}:{:06.3};{y};{:.4};", sec % 60.0, v * 500.0);
                }
                for x in 0..cols {
                    let u = x as f64 / cols as f64;
                    let mut z = 12.0 + 3.0 * u + 1.5 * (v * 12.0).sin() * (u * 3.1).sin();
                    if (u * 8.0).fract() < 0.12 { z -= 2.0; }
                    if ((u - 0.2 - v * 0.5) * 400.0).abs() < 1.0 { z -= 1.5; }
                    let r = ((u - 0.6).powi(2) + (v - 0.4).powi(2)).sqrt();
                    if r < 0.12 { z += (0.0144 - r * r).sqrt() * 30.0; }
                    z += noise((y * cols + x) as u64) * 0.03;
                    if noise((y * 7 + x * 1_000_003) as u64) > 0.4995 { z = -999.0; }
                    if x > 0 { s.push(';'); }
                    let _ = write!(s, "{z:.3}");
                }
                s.push('\n');
                s
            })
            .collect();
        for p in parts { w.write_all(p.as_bytes())?; }
    }
    w.flush()
}
