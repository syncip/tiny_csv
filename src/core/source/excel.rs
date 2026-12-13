//! Tabellenmappen: xlsx, xlsm, xlsb, xls und ods

use super::table::{Val, clock, date, rows, text};
use super::{DECIMAL, DELIM, Part, Sink, err};
use crate::core::doc::Shape;
use crate::core::job::Progress;
use crate::core::parse::days_from_civil;
use calamine::{Data, ExcelDateTime, Reader, SheetType, SheetVisible, Sheets, open_workbook_auto_from_rs};
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

fn book(path: &Path) -> Result<Sheets<Cursor<Arc<[u8]>>>, String> {
    let all: Arc<[u8]> = std::fs::read(path).map_err(err)?.into();
    open_workbook_auto_from_rs(Cursor::new(all)).map_err(|e| format!("Die Mappe ist nicht lesbar: {e}"))
}

pub fn sheets(path: &Path) -> Result<Vec<Part>, String> {
    let b = book(path)?;
    let tables = b.sheets_metadata().iter().filter(|s| s.typ == SheetType::WorkSheet);
    let info = |s: &calamine::Sheet| if s.visible == SheetVisible::Visible { "Tabellenblatt" } else { "Ausgeblendetes Tabellenblatt" };
    Ok(tables.enumerate().map(|(i, s)| Part { name: s.name.clone(), info: info(s).into(), rows: i as u64, problem: None }).collect())
}

fn time(t: &ExcelDateTime, out: &mut Vec<u8>) {
    let v = t.as_f64();
    let whole_day = v.fract() == 0.0;
    if t.is_duration() || (0.0..1.0).contains(&v) {
        return clock((v * 86_400_000.0).round() as i64, 1000, out);
    }
    let (y, m, d, h, min, s, ms) = t.to_ymd_hms_milli();
    date(days_from_civil(y as i64, m as i64, d as i64), out);
    if !whole_day {
        out.push(b' ');
        clock(((h as i64 * 60 + min as i64) * 60 + s as i64) * 1000 + ms as i64, 1000, out);
    }
}

pub fn write(path: &Path, sheet: &str, sink: &mut Sink, p: &Progress) -> Result<Shape, String> {
    let r = book(path)?.worksheet_range(sheet).map_err(|e| format!("„{sheet}“ ist nicht lesbar: {e}"))?;
    let (n, width) = r.get_size();
    if n == 0 {
        return Err(format!("Das Blatt „{sheet}“ ist leer."));
    }
    p.total.store(n as u64, Relaxed);
    rows(sink, n, width, p, |i, out| {
        for (c, v) in r[i].iter().enumerate() {
            if c > 0 {
                out.push(DELIM);
            }
            match v {
                Data::Empty => {}
                Data::Int(i) => Val::Int(*i as i128).put(out),
                Data::Float(f) => Val::F64(*f).put(out),
                Data::Bool(b) => out.push(b'0' + *b as u8),
                Data::DateTime(t) => time(t, out),
                Data::String(s) | Data::DurationIso(s) => text(s, out),
                Data::DateTimeIso(s) => text(&s.replace('T', " "), out),
                Data::Error(e) => text(&e.to_string(), out),
            }
        }
    })?;
    // Wo Kopf und Daten beginnen, ist in jeder Mappe anders.
    Ok(Shape::Detect(Some((DELIM, DECIMAL))))
}
