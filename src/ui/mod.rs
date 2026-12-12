pub mod app;
mod chart;
mod colors;
mod gpu;
mod surface;
mod table;
#[cfg(test)]
mod tests;

use eframe::egui::{DragValue, emath::Numeric};

/// Zahlenfeld, das Komma und Punkt annimmt und mit Komma anzeigt.
fn num<N: Numeric>(v: &mut N) -> DragValue<'_> {
    DragValue::new(v)
        .custom_parser(parse_num)
        .custom_formatter(fmt_num)
}

fn parse_num(t: &str) -> Option<f64> {
    let mut t: String = t.chars().filter(|c| !c.is_whitespace()).map(|c| if c == '\u{2212}' { '-' } else { c }).collect();
    if t.contains(',') {
        t = t.replace('.', "").replace(',', ".");
    }
    t.parse().ok().filter(|v: &f64| v.is_finite())
}

fn fmt_num(v: f64, dec: std::ops::RangeInclusive<usize>) -> String {
    eframe::egui::emath::format_with_decimals_in_range(v, dec).replace('.', ",")
}
