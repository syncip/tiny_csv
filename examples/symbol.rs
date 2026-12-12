//! Zeichnet das Programmsymbol nach assets/: `cargo run --example symbol`

use image::{Rgba, RgbaImage, imageops};

fn main() {
    let n = 1024u32;
    let s = n as f32;
    let img = RgbaImage::from_fn(n, n, |x, y| {
        let (u, v) = ((x as f32 + 0.5) / s, (y as f32 + 0.5) / s);
        let (r, m) = (0.2, 0.04);
        let d = |a: f32| ((a - 0.5).abs() - (0.5 - m - r)).max(0.0);
        if d(u).hypot(d(v)) > r {
            return Rgba([0, 0, 0, 0]);
        }
        let curve = |u: f32| 0.56 - 0.24 * ((u - 0.15) * 8.2).sin() * (1.15 - u);
        let near = (-60..=60)
            .map(|k| { let a = u + k as f32 * 0.0015; (a, curve(a)) })
            .filter(|(a, _)| (0.14..=0.86).contains(a))
            .map(|(a, b)| (a - u).hypot(b - v))
            .fold(f32::MAX, f32::min);
        if near < 0.045 {
            return Rgba([255, 255, 255, 255]);
        }
        let line = |a: f32| [0.27, 0.5, 0.73].iter().any(|g| (a - g).abs() < 0.008);
        let k = 1.0 - v * 0.35;
        let c = [0x25 as f32 * k, 0x7d as f32 * k, 0xe0 as f32 * k];
        let w = if line(u) || line(v) { 0.28 } else { 0.0 };
        Rgba([0, 1, 2, 3].map(|i| if i == 3 { 255 } else { (c[i] + (255.0 - c[i]) * w) as u8 }))
    });
    let small = imageops::resize(&img, 256, 256, imageops::FilterType::Lanczos3);
    small.save("assets/icon.png").unwrap();
    small.save("assets/icon.ico").unwrap();
}
