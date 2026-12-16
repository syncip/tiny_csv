//! Export als Parquet-Datei oder Excel-Mappe. Zahlenspalten werden zu Zahlen, Zeitspalten zu Zeitangaben, alles andere
//! bleibt Text. Ungültige Werte stehen wie in der Datei darin; die Regeln dafür gelten nur in der Anzeige.

use super::calc::letters;
use super::detect::Kind;
use super::job::Progress;
use super::parse::parse_num;
use super::save::SaveOpts;
use super::view::View;
use ::parquet::basic::{Compression, LogicalType, Repetition, TimeUnit, TimestampType, Type as Phys, ZstdLevel};
use ::parquet::data_type::{ByteArray, ByteArrayType, DoubleType, Int32Type, Int64Type};
use ::parquet::file::metadata::KeyValue;
use ::parquet::file::properties::WriterProperties;
use ::parquet::file::writer::SerializedFileWriter;
use ::parquet::schema::types::Type;
use rayon::prelude::*;
use std::io::{self, Seek, Write};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

/// Größte Mappe, die Excel öffnet
pub const XLSX_ROWS: u64 = 1_048_576;
pub const XLSX_COLS: usize = 16_384;

/// Werte einer Spalte in einem Block von Zeilen
enum Cells {
    Num(Vec<f64>),
    /// Sekunden seit 1970 oder seit Mitternacht
    Time(Vec<f64>),
    Text(Vec<String>),
}

/// Was geschrieben wird
struct Plan {
    cols: Vec<usize>,
    names: Vec<String>,
    units: Vec<String>,
    kinds: Vec<Kind>,
    /// Datenzeilen und Schrittweite
    rows: Range<u64>,
    step: u64,
}

impl Plan {
    fn new(v: &View, o: &SaveOpts) -> Self {
        let n = v.n_rows();
        let start = v.fmt.data_start.min(n);
        let rows = o.rows.as_ref().map_or(start..n, |r| (start + r.start).min(n)..start.saturating_add(r.end).min(n));
        let all = v.n_cols();
        let cols: Vec<usize> = o.cols.as_ref().map_or(0..all, |r| r.start.min(all)..r.end.min(all)).collect();
        let names = cols.iter().map(|&c| v.col_name(c)).collect();
        let units = cols.iter().map(|&c| v.col_unit(c)).collect();
        let kinds = cols.iter().map(|&c| v.kind(c)).collect();
        Self { cols, names, units, kinds, rows, step: o.step.max(1) }
    }

    fn count(&self) -> u64 {
        (self.rows.end.saturating_sub(self.rows.start)).div_ceil(self.step)
    }

    /// Liest die Zeilen `r` (Teil von `rows`), jede `step`-te.
    fn read(&self, v: &View, r: Range<u64>) -> Vec<Cells> {
        let keep = |row: u64| (row - self.rows.start).is_multiple_of(self.step);
        const PART: u64 = 4096;
        let parts: Vec<Range<u64>> = (r.start..r.end).step_by(PART as usize).map(|a| a..(a + PART).min(r.end)).collect();
        // Text und Zahlen zeilenweise, wie sie in der Tabelle stehen
        let plain: Vec<Vec<Vec<String>>> = parts
            .par_iter()
            .map(|p| {
                let mut out = vec![vec![]; self.cols.len()];
                v.for_rows(p.clone(), |row, src, _| {
                    if !keep(row) {
                        return;
                    }
                    for (k, &c) in self.cols.iter().enumerate() {
                        if !self.kinds[k].is_time() {
                            out[k].push(v.cell_src(row, src, v.col_src(c)));
                        }
                    }
                });
                out
            })
            .collect();
        let mut out = vec![];
        for (k, &c) in self.cols.iter().enumerate() {
            let kind = self.kinds[k];
            if kind.is_time() {
                let all = v.cell_values(r.clone(), c..c + 1);
                out.push(Cells::Time(all.into_iter().enumerate().filter(|(i, _)| keep(r.start + *i as u64)).map(|e| e.1).collect()));
                continue;
            }
            let texts = plain.iter().flat_map(|p| p[k].iter());
            out.push(if kind == Kind::Number {
                Cells::Num(texts.map(|t| parse_num(t.trim().as_bytes(), v.fmt.decimal).unwrap_or(f64::NAN)).collect())
            } else {
                Cells::Text(plain.iter().flat_map(|p| p[k].iter().cloned()).collect())
            });
        }
        out
    }

    /// Geht die Zeilen in Blöcken durch.
    fn blocks(&self, v: &View, p: &Progress, mut f: impl FnMut(Vec<Cells>) -> io::Result<()>) -> io::Result<()> {
        let block = 65_536 * self.step;
        p.total.store(self.rows.end.saturating_sub(self.rows.start), Relaxed);
        let mut pos = self.rows.start;
        while pos < self.rows.end {
            if p.cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Abgebrochen"));
            }
            let end = (pos + block).min(self.rows.end);
            f(self.read(v, pos..end))?;
            p.add(end - pos);
            pos = end;
        }
        Ok(())
    }
}

fn pq(e: ::parquet::errors::ParquetError) -> io::Error {
    io::Error::other(e.to_string())
}

/// Spaltennamen müssen in Parquet eindeutig sein.
fn unique(names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for n in names {
        let base = if n.trim().is_empty() { "Spalte".to_owned() } else { n.clone() };
        let mut name = base.clone();
        let mut k = 2;
        while out.contains(&name) {
            name = format!("{base} ({k})");
            k += 1;
        }
        out.push(name);
    }
    out
}

pub fn parquet<W: Write + Send>(v: &View, o: &SaveOpts, w: W, p: &Progress) -> io::Result<()> {
    let plan = Plan::new(v, o);
    let names = unique(&plan.names);
    let micros = || TimestampType { is_adjusted_to_u_t_c: false, unit: TimeUnit::MICROS };
    let fields = names
        .iter()
        .zip(&plan.kinds)
        .map(|(n, k)| {
            let (phys, logical) = match k {
                Kind::Number => (Phys::DOUBLE, None),
                Kind::Time => (Phys::INT64, Some(LogicalType::Timestamp(micros()))),
                Kind::Date => (Phys::INT32, Some(LogicalType::Date)),
                Kind::Clock => (Phys::INT64, Some(LogicalType::Time(micros()))),
                Kind::Text => (Phys::BYTE_ARRAY, Some(LogicalType::String)),
            };
            Type::primitive_type_builder(n, phys).with_repetition(Repetition::OPTIONAL).with_logical_type(logical).build().map(Arc::new)
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(pq)?;
    let schema = Arc::new(Type::group_type_builder("tabelle").with_fields(fields).build().map_err(pq)?);
    // Einheiten gehen als Metadaten mit, damit andere Programme sie finden.
    let units: Vec<String> = names.iter().zip(&plan.units).filter(|(_, u)| !u.is_empty()).map(|(n, u)| format!("{n}={u}")).collect();
    let meta = (!units.is_empty()).then(|| vec![KeyValue::new("tiny_csv.einheiten".into(), units.join("\n"))]);
    let props = WriterProperties::builder().set_compression(Compression::ZSTD(ZstdLevel::default())).set_key_value_metadata(meta).build();
    let mut out = SerializedFileWriter::new(w, schema, Arc::new(props)).map_err(pq)?;
    plan.blocks(v, p, |cells| {
        let mut group = out.next_row_group().map_err(pq)?;
        for (k, c) in cells.into_iter().enumerate() {
            let mut col = group.next_column().map_err(pq)?.ok_or_else(|| io::Error::other("Spalte fehlt"))?;
            let def: Vec<i16> = match &c {
                Cells::Num(x) | Cells::Time(x) => x.iter().map(|v| v.is_finite() as i16).collect(),
                Cells::Text(t) => t.iter().map(|s| !s.is_empty() as i16).collect(),
            };
            match c {
                Cells::Num(x) => {
                    let x: Vec<f64> = x.into_iter().filter(|v| v.is_finite()).collect();
                    col.typed::<DoubleType>().write_batch(&x, Some(&def), None).map_err(pq)?;
                }
                Cells::Time(x) => {
                    let x = x.into_iter().filter(|v| v.is_finite());
                    if plan.kinds[k] == Kind::Date {
                        let days: Vec<i32> = x.map(|s| (s / 86_400.0).floor() as i32).collect();
                        col.typed::<Int32Type>().write_batch(&days, Some(&def), None).map_err(pq)?;
                    } else {
                        let us: Vec<i64> = x.map(|s| (s * 1e6).round() as i64).collect();
                        col.typed::<Int64Type>().write_batch(&us, Some(&def), None).map_err(pq)?;
                    }
                }
                Cells::Text(t) => {
                    let t: Vec<ByteArray> = t.into_iter().filter(|s| !s.is_empty()).map(|s| ByteArray::from(s.into_bytes())).collect();
                    col.typed::<ByteArrayType>().write_batch(&t, Some(&def), None).map_err(pq)?;
                }
            }
            col.close().map_err(pq)?;
        }
        group.close().map_err(pq)?;
        Ok(())
    })?;
    out.close().map_err(pq)?;
    Ok(())
}

/// Text für XML, ohne Zeichen, die dort nicht erlaubt sind
fn xml(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
}

/// Formate der Zellen: 0 normal, 1 fett, 2 Datum und Uhrzeit, 3 Datum, 4 Uhrzeit
const STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
<numFmts count="3"><numFmt numFmtId="164" formatCode="dd.mm.yyyy hh:mm:ss.000"/><numFmt numFmtId="165" formatCode="dd.mm.yyyy"/><numFmt numFmtId="166" formatCode="hh:mm:ss.000"/></numFmts>
<fonts count="2"><font><sz val="11"/><name val="Calibri"/></font><font><b/><sz val="11"/><name val="Calibri"/></font></fonts>
<fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>
<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>
<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
<cellXfs count="5"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"/><xf numFmtId="164" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="165" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="166" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/></cellXfs>
</styleSheet>"#;

const TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/></Types>"#;

const RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

const BOOK_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;

/// Excel zählt Tage ab dem 30.12.1899.
fn serial(secs: f64, clock: bool) -> f64 {
    if clock { secs / 86_400.0 } else { secs / 86_400.0 + 25_569.0 }
}

struct Sheet {
    xml: String,
    row: u64,
}

impl Sheet {
    fn start_row(&mut self) {
        self.row += 1;
        self.xml.push_str(&format!("<row r=\"{}\">", self.row));
    }

    fn text(&mut self, col: usize, s: &str, style: u8) {
        if s.is_empty() {
            return;
        }
        self.xml.push_str(&format!("<c r=\"{}{}\" t=\"inlineStr\"", letters(col), self.row));
        if style > 0 {
            self.xml.push_str(&format!(" s=\"{style}\""));
        }
        self.xml.push_str("><is><t xml:space=\"preserve\">");
        xml(s, &mut self.xml);
        self.xml.push_str("</t></is></c>");
    }

    fn num(&mut self, col: usize, v: f64, style: u8) {
        if !v.is_finite() {
            return;
        }
        self.xml.push_str(&format!("<c r=\"{}{}\"", letters(col), self.row));
        if style > 0 {
            self.xml.push_str(&format!(" s=\"{style}\""));
        }
        self.xml.push_str(&format!("><v>{v}</v></c>"));
    }
}

pub fn xlsx<W: Write + Seek>(v: &View, o: &SaveOpts, w: W, p: &Progress) -> io::Result<()> {
    use zip::write::SimpleFileOptions;
    let plan = Plan::new(v, o);
    let units = plan.units.iter().any(|u| !u.is_empty());
    let head = if o.meta { 0..v.fmt.table_top().min(plan.rows.start) } else { 0..0 };
    let total = head.end - head.start + 1 + units as u64 + plan.count();
    if total > XLSX_ROWS || plan.cols.len() > XLSX_COLS {
        return Err(io::Error::other(format!(
            "Excel fasst höchstens {XLSX_ROWS} Zeilen und {XLSX_COLS} Spalten, hier wären es {total} Zeilen und {} Spalten. Wähle einen Ausschnitt oder dünne aus",
            plan.cols.len()
        )));
    }
    let mut z = zip::ZipWriter::new(w);
    // ZIP64 nur, wo nötig: Manche Programme kommen damit nicht zurecht.
    let large = total * plan.cols.len() as u64 * 40 > 3 << 30;
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).large_file(large);
    let zerr = |e: zip::result::ZipError| io::Error::other(e.to_string());
    for (name, text) in [("[Content_Types].xml", TYPES), ("_rels/.rels", RELS), ("xl/_rels/workbook.xml.rels", BOOK_RELS), ("xl/styles.xml", STYLES)] {
        z.start_file(name, opts).map_err(zerr)?;
        z.write_all(text.as_bytes())?;
    }
    let mut book = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name=""#,
    );
    xml("Tabelle1", &mut book);
    book.push_str(r#"" sheetId="1" r:id="rId1"/></sheets></workbook>"#);
    z.start_file("xl/workbook.xml", opts).map_err(zerr)?;
    z.write_all(book.as_bytes())?;

    z.start_file("xl/worksheets/sheet1.xml", opts).map_err(zerr)?;
    let mut s = Sheet { xml: String::new(), row: 0 };
    s.xml.push_str(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#);
    // Kopfzeile und Einheiten bleiben beim Blättern stehen.
    let top = head.end - head.start + 1 + units as u64;
    s.xml.push_str(&format!(
        r#"<sheetViews><sheetView workbookViewId="0"><pane ySplit="{top}" topLeftCell="A{}" activePane="bottomLeft" state="frozen"/></sheetView></sheetViews><sheetData>"#,
        top + 1
    ));
    for r in head {
        s.start_row();
        for c in 0..v.n_cols() {
            let t = v.cell(r, c);
            match parse_num(t.trim().as_bytes(), v.fmt.decimal) {
                Some(x) => s.num(c, x, 0),
                None => s.text(c, &t, 0),
            }
        }
        s.xml.push_str("</row>");
    }
    s.start_row();
    for (k, n) in plan.names.iter().enumerate() {
        s.text(k, n, 1);
    }
    s.xml.push_str("</row>");
    if units {
        s.start_row();
        for (k, u) in plan.units.iter().enumerate() {
            s.text(k, u, 0);
        }
        s.xml.push_str("</row>");
    }
    z.write_all(s.xml.as_bytes())?;
    s.xml.clear();
    let kinds = plan.kinds.clone();
    plan.blocks(v, p, |cells| {
        let n = cells.first().map_or(0, |c| match c {
            Cells::Num(x) | Cells::Time(x) => x.len(),
            Cells::Text(t) => t.len(),
        });
        for i in 0..n {
            s.start_row();
            for (k, c) in cells.iter().enumerate() {
                match c {
                    Cells::Num(x) => s.num(k, x[i], 0),
                    Cells::Time(x) => {
                        let style = match kinds[k] {
                            Kind::Date => 3,
                            Kind::Clock => 4,
                            _ => 2,
                        };
                        s.num(k, serial(x[i], kinds[k] == Kind::Clock), style);
                    }
                    Cells::Text(t) => s.text(k, &t[i], 0),
                }
            }
            s.xml.push_str("</row>");
            if s.xml.len() > 4 << 20 {
                z.write_all(s.xml.as_bytes())?;
                s.xml.clear();
            }
        }
        Ok(())
    })?;
    s.xml.push_str("</sheetData></worksheet>");
    z.write_all(s.xml.as_bytes())?;
    z.finish().map_err(zerr)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{serial, unique};

    #[test]
    fn eindeutige_namen() {
        let n = |v: &[&str]| unique(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(n(&["a", "a", "", "a"]), ["a", "a (2)", "Spalte", "a (3)"]);
    }

    #[test]
    fn excel_tage() {
        assert_eq!(serial(0.0, false), 25_569.0);
        assert_eq!(serial(43_200.0, true), 0.5);
    }
}
