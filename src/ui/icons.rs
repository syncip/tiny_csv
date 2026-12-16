//! Symbole als Linienzeichnung im Raster 24 × 24. So passen Strichstärke und Größe überall zusammen.

use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};

/// Anweisungen: `M x y` Anfang, `L x y` Linie, `Z` schließen, `C x y r` Kreis, `R x0 y0 x1 y1` Rechteck,
/// `F` nächste Form füllen, `A` ab hier in der Akzentfarbe.
pub type Icon = &'static str;

pub const OPEN: Icon = "M 3 19 L 3 5 L 9 5 L 11 7 L 19 7 L 19 10 M 3 19 L 6.5 10 L 22 10 L 19 19 Z";
pub const SAVE: Icon = "M 4 4 L 17 4 L 20 7 L 20 20 L 4 20 Z R 8 4 15 9 A R 7 13 17 20";
pub const RECENT: Icon = "C 12 12 8.5 A M 12 7 L 12 12 L 15.5 14";
pub const EXPORT: Icon = "M 11 4 L 4 4 L 4 20 L 20 20 L 20 13 A M 11 13 L 20 4 M 14 4 L 20 4 L 20 10";
pub const IMAGE: Icon = "R 3 5 21 19 A C 8 10 1.6 M 3.5 18 L 10 13 L 13 16 L 17 11 L 20.5 15";
pub const UNDO: Icon = "M 9 5 L 4 10 L 9 15 M 4 10 L 14 10 L 18 12 L 19.5 15 L 18 18 L 14 20 L 10 20";
pub const REDO: Icon = "M 15 5 L 20 10 L 15 15 M 20 10 L 10 10 L 6 12 L 4.5 15 L 6 18 L 10 20 L 14 20";
pub const SEARCH: Icon = "C 10 10 6.5 A M 14.8 14.8 L 21 21";
pub const IMPORT: Icon = "M 20 10 L 20 4 L 4 4 L 4 20 L 10 20 M 4 9 L 20 9 M 10 4 L 10 20 A M 16 12 L 16 20 M 12.5 16.5 L 16 20 L 19.5 16.5";
pub const FORMULA: Icon = "R 4 4 20 20 M 4 9 L 20 9 M 10 4 L 10 20 A M 12.5 14.5 L 17.5 14.5 M 15 12 L 15 17";
pub const FILTER: Icon = "M 3 15 L 5 8 L 7 17 L 9 7 L 11 18 L 13 8 L 15 16 L 17 7 L 19 15 L 21 9 A M 3 12 L 7 12.5 L 12 13 L 17 11.5 L 21 12";
pub const ZERO: Icon = "M 3 13 L 6 14 L 9 12.5 L 12 13.5 L 15 6 L 21 4.5 A R 3 9.5 12.5 17 M 3 20.5 L 21 20.5";
pub const SUM: Icon = "M 18 7 L 18 4.5 L 6 4.5 L 13 12 L 6 19.5 L 18 19.5 L 18 17";
pub const LINE: Icon = "M 3 3 L 3 21 L 21 21 A M 5.5 17 L 9.5 11 L 13.5 14 L 20 5";
pub const SCATTER: Icon = "M 3 3 L 3 21 L 21 21 A F C 7 16.5 1.4 F C 10 11.5 1.4 F C 13.5 14 1.4 F C 15.5 8.5 1.4 F C 19.5 6 1.4";
pub const BAR: Icon = "M 3 3 L 3 21 L 21 21 A F R 6 13 9 20 F R 11 7 14 20 F R 16 10 19 20";
pub const HISTOGRAM: Icon = "M 3 3 L 3 21 L 21 21 A M 5 20 L 5 16 L 8 16 L 8 10 L 11 10 L 11 6 L 14 6 L 14 11 L 17 11 L 17 17 L 20 17 L 20 20";
pub const SPECTRUM: Icon = "M 3 3 L 3 21 L 21 21 A M 5 19 L 7 19 L 8 6 L 9 19 L 13 19 L 14 11 L 15 19 L 18 19 L 18.6 15 L 19.2 19 L 21 19";
pub const HEATMAP: Icon = "R 4 4 20 20 A F R 4 4 9.3 9.3 F R 14.6 4 20 9.3 F R 9.3 9.3 14.6 14.6 F R 4 14.6 9.3 20";
pub const FIT: Icon = "M 4 9 L 4 4 L 9 4 M 15 4 L 20 4 L 20 9 M 20 15 L 20 20 L 15 20 M 9 20 L 4 20 L 4 15 A R 8 8 16 16";
pub const REGION: Icon = "C 10 10 6.5 M 14.8 14.8 L 21 21 A R 7 8 13 12";
pub const ZOOM_IN: Icon = "C 10 10 6.5 M 14.8 14.8 L 21 21 A M 7 10 L 13 10 M 10 7 L 10 13";
pub const ZOOM_OUT: Icon = "C 10 10 6.5 M 14.8 14.8 L 21 21 A M 7 10 L 13 10";
pub const FIT_Y: Icon = "M 5 3.5 L 19 3.5 M 5 20.5 L 19 20.5 A M 12 7 L 12 17 M 9 10 L 12 7 L 15 10 M 9 14 L 12 17 L 15 14";
pub const MOVE: Icon = "A M 12 3 L 12 21 M 3 12 L 21 12 M 9 6 L 12 3 L 15 6 M 9 18 L 12 21 L 15 18 M 6 9 L 3 12 L 6 15 M 18 9 L 21 12 L 18 15";
pub const SNAP: Icon = "M 3 17 L 8 17 L 12 9 L 16 17 L 21 17 A C 12 9 4.5";
pub const BEST_FIT: Icon = "M 3 14 L 8 13 L 12 5 L 16 13 L 21 14 A M 3 18.5 L 8 17.5 L 12 9.5 L 16 17.5 L 21 18.5";
pub const OUTLIER: Icon = "M 3 17 L 7 15 L 11 17 M 15 16 L 18 17 L 21 15 A M 11 17 L 13 5 L 15 16 C 13 5 2.2";
pub const MEAN: Icon = "M 3 15 L 6 8 L 9 16 L 12 8 L 15 16 L 18 8 L 21 15 A M 3 12 L 21 12";
pub const LOW: Icon = "M 3 5 L 8 8 L 12 18 L 16 8 L 21 5 A F C 12 18 2.2";
pub const HIGH: Icon = "M 3 19 L 8 16 L 12 6 L 16 16 L 21 19 A F C 12 6 2.2";
pub const PLANE: Icon = "A F M 2.5 15 L 9 8 L 21.5 8 L 15 15 Z M 12 19 L 12 22";
pub const ONE: Icon = "R 4 4 20 20 A M 6 16 L 10 9 L 14 13 L 18 7";
pub const PER_UNIT: Icon = "R 4 4 20 11 R 4 13 20 20 A M 6 9 L 12 6 L 18 8 M 6 18 L 12 15 L 18 17";
pub const PER_COLUMN: Icon = "R 4 3 20 8 R 4 9.5 20 14.5 R 4 16 20 21 A M 6 6 L 18 5 M 6 12.5 L 18 11.5 M 6 19 L 18 18";
pub const AXES: Icon = "M 4 3 L 4 16 M 2 5 L 4 3 L 6 5 M 9 16 L 22 16 M 20 14 L 22 16 L 20 18 A M 9 3 L 9 16 M 7 5 L 9 3 L 11 5 M 4 21 L 22 21 M 20 19 L 22 21 L 20 23";
pub const VIEW_3D: Icon = "M 12 3 L 20 7.5 L 20 16.5 L 12 21 L 4 16.5 L 4 7.5 Z A M 4 7.5 L 12 12 L 20 7.5 M 12 12 L 12 21";
pub const VIEW_TOP: Icon = "M 12 3 L 20 7.5 L 20 16.5 L 12 21 L 4 16.5 L 4 7.5 Z M 12 12 L 12 21 A F M 12 3 L 20 7.5 L 12 12 L 4 7.5 Z";
pub const VIEW_FRONT: Icon = "M 12 3 L 20 7.5 L 20 16.5 L 12 21 L 4 16.5 L 4 7.5 Z M 12 12 L 20 7.5 A F M 4 7.5 L 12 12 L 12 21 L 4 16.5 Z";
pub const VIEW_SIDE: Icon = "M 12 3 L 20 7.5 L 20 16.5 L 12 21 L 4 16.5 L 4 7.5 Z M 12 12 L 4 7.5 A F M 20 7.5 L 12 12 L 12 21 L 20 16.5 Z";
pub const INFO: Icon = "C 12 12 8.5 M 12 11 L 12 17 F C 12 7.6 0.9";
pub const THEME: Icon = "C 12 12 8.5 F M 12 3.5 L 15.3 4.2 L 18 6 L 19.8 8.7 L 20.5 12 L 19.8 15.3 L 18 18 L 15.3 19.8 L 12 20.5 Z";
pub const CLOSE: Icon = "M 7 7 L 17 17 M 17 7 L 7 17";
pub const EYE: Icon = "M 2 12 L 6 8 L 12 6 L 18 8 L 22 12 L 18 16 L 12 18 L 6 16 Z F C 12 12 2.8";
pub const EYE_OFF: Icon = "M 2 12 L 6 8 L 12 6 L 18 8 L 22 12 L 18 16 L 12 18 L 6 16 Z M 5 20 L 19 4";
pub const RESET: Icon = "M 19 13 L 17.5 16.5 L 14 18.5 L 10 18.5 L 6.5 16 L 5 12 L 6.5 8 L 10 5.5 L 14.5 5.5 L 18 8.5 M 18.5 4 L 18 8.5 L 13.5 8.5";
pub const MEASURE: Icon = "M 3 20.5 L 21 20.5 M 3 18.5 L 3 22.5 M 21 18.5 L 21 22.5 M 5 16 L 9 10 L 13 12 L 19 4 A M 3 17 L 21 3.5";
pub const CURSOR: Icon = "M 3 20 L 7 14 L 11 16 L 15 8 L 21 6 A M 8 3 L 8 21 M 16 3 L 16 21";
pub const ERASE: Icon = "F C 5 17 1.5 F C 10 14 1.5 F C 15 16 1.5 F C 20 13 1.5 A R 7.5 2.5 16.5 10.5 M 10 4.5 L 14 8.5 M 14 4.5 L 10 8.5";
pub const CHECK: Icon = "R 4 3 20 21 M 8 8 L 16 8 M 8 12 L 11 12 A M 10 16 L 13 19 L 21 10";
pub const LINK: Icon = "R 3 3 11 11 R 13 13 21 21 A M 14 7 L 18 7 L 18 10.5 M 10 17 L 6 17 L 6 13.5";
pub const UP: Icon = "M 12 19 L 12 5 M 6.5 10.5 L 12 5 L 17.5 10.5";
pub const FX: Icon = "M 10 4.5 L 8.5 5.5 L 6 18.5 L 4.5 19.5 M 5 10 L 10 10 A M 12 11 L 19 19 M 19 11 L 12 19";

/// Zeichnet ein Symbol in `rect`.
pub fn paint(p: &Painter, rect: Rect, icon: Icon, ink: Color32, accent: Color32) {
    let k = rect.width().min(rect.height()) / 24.0;
    let o = rect.center() - vec2(12.0, 12.0) * k;
    let at = |x: f32, y: f32| -> Pos2 { pos2(o.x + x * k, o.y + y * k) };
    let width = (1.5 * k).clamp(1.1, 1.8);
    let (mut color, mut fill) = (ink, false);
    let mut path: Vec<Pos2> = vec![];
    let mut t = icon.split_ascii_whitespace();
    let flush = |path: &mut Vec<Pos2>, color: Color32| {
        if path.len() > 1 {
            p.add(Shape::line(std::mem::take(path), Stroke::new(width, color)));
        }
        path.clear();
    };
    while let Some(c) = t.next() {
        let mut n = || t.next().and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
        match c {
            "L" => path.push(at(n(), n())),
            "Z" => {
                let pts = std::mem::take(&mut path);
                let shade = if std::mem::take(&mut fill) { color.gamma_multiply(0.35) } else { Color32::TRANSPARENT };
                p.add(Shape::convex_polygon(pts, shade, Stroke::new(width, color)));
            }
            _ => {
                flush(&mut path, color);
                match c {
                    "M" => path.push(at(n(), n())),
                    "C" => {
                        let (center, r) = (at(n(), n()), n() * k);
                        if std::mem::take(&mut fill) {
                            p.circle_filled(center, r, color);
                        } else {
                            p.circle_stroke(center, r, Stroke::new(width, color));
                        }
                    }
                    "R" => {
                        let r = Rect::from_min_max(at(n(), n()), at(n(), n()));
                        if std::mem::take(&mut fill) {
                            p.rect_filled(r, 0.0, color.gamma_multiply(0.75));
                        } else {
                            p.rect_stroke(r, 1.0, Stroke::new(width, color), StrokeKind::Middle);
                        }
                    }
                    "F" => fill = true,
                    "A" => color = accent,
                    _ => {}
                }
            }
        }
    }
    flush(&mut path, color);
}
