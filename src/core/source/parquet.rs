//! Parquet-Dateien

use super::table::{Cells, Matrix, Num, Show, body, header};
use super::{Sink, err, fixed};
use crate::core::doc::Shape;
use crate::core::job::Progress;
use ::parquet::basic::{ConvertedType, LogicalType, TimeUnit, Type};
use ::parquet::column::reader::{ColumnReader, ColumnReaderImpl};
use ::parquet::data_type::DataType;
use ::parquet::file::reader::{FileReader, SerializedFileReader};
use ::parquet::schema::types::ColumnDescriptor;
use rayon::prelude::*;
use std::fs::File;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

/// So viele Zeilen entstehen auf einmal.
const BATCH: usize = 16_384;

#[derive(Clone, Copy)]
enum Meaning {
    Show(Show),
    Unsigned,
    Uuid,
    Half,
}

fn per(u: &TimeUnit) -> i64 {
    match u {
        TimeUnit::MILLIS => 1_000,
        TimeUnit::MICROS => 1_000_000,
        TimeUnit::NANOS => 1_000_000_000,
    }
}

fn meaning(c: &ColumnDescriptor) -> Meaning {
    let show = |s| Meaning::Show(s);
    match c.logical_type_ref() {
        Some(LogicalType::Timestamp(t)) => return show(Show::Time(per(&t.unit))),
        Some(LogicalType::Time(t)) => return show(Show::Clock(per(&t.unit))),
        Some(LogicalType::Date) => return show(Show::Date),
        Some(LogicalType::Decimal(d)) => return show(Show::Decimal(d.scale.max(0) as u32)),
        Some(LogicalType::Integer(i)) if !i.is_signed => return Meaning::Unsigned,
        Some(LogicalType::Uuid) => return Meaning::Uuid,
        Some(LogicalType::Float16) => return Meaning::Half,
        _ => {}
    }
    match c.converted_type() {
        ConvertedType::TIMESTAMP_MILLIS => show(Show::Time(1_000)),
        ConvertedType::TIMESTAMP_MICROS => show(Show::Time(1_000_000)),
        ConvertedType::TIME_MILLIS => show(Show::Clock(1_000)),
        ConvertedType::TIME_MICROS => show(Show::Clock(1_000_000)),
        ConvertedType::DATE => show(Show::Date),
        ConvertedType::DECIMAL => show(Show::Decimal(c.type_scale().max(0) as u32)),
        ConvertedType::UINT_8 | ConvertedType::UINT_16 | ConvertedType::UINT_32 | ConvertedType::UINT_64 => Meaning::Unsigned,
        _ => show(Show::Number),
    }
}

/// Liest bis zu `BATCH` Werte; Lücken erhalten einen Platzhalter.
fn take<T: DataType>(r: &mut ColumnReaderImpl<T>, optional: i16) -> Result<(Vec<T::T>, Option<Vec<bool>>), String> {
    let (mut values, mut levels) = (Vec::with_capacity(BATCH), vec![]);
    r.read_records(BATCH, (optional > 0).then_some(&mut levels), None, &mut values).map_err(err)?;
    if optional == 0 {
        return Ok((values, None));
    }
    let valid: Vec<bool> = levels.iter().map(|l| *l == optional).collect();
    let mut it = values.into_iter();
    let full = valid.iter().map(|v| if *v { it.next().unwrap_or_default() } else { T::T::default() }).collect();
    Ok((full, Some(valid)))
}

fn wide(b: &[u8]) -> i128 {
    let sign = if b.first().is_some_and(|b| b & 0x80 != 0) { -1 } else { 0 };
    b.iter().fold(sign, |v, b| v << 8 | *b as i128)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Halbe Genauigkeit nach IEEE 754
fn half(b: &[u8]) -> f32 {
    let Ok(b) = b.try_into().map(u16::from_le_bytes) else { return f32::NAN };
    let (e, m) = ((b >> 10 & 31) as i32, (b & 1023) as f32);
    let v = match e {
        0 => m * 2f32.powi(-24),
        31 if m == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    };
    if b >> 15 == 1 { -v } else { v }
}

fn column(r: &mut ColumnReader, c: &ColumnDescriptor) -> Result<Matrix, String> {
    let (opt, what) = (c.max_def_level(), meaning(c));
    let show = if let Meaning::Show(s) = what { s } else { Show::Number };
    let unsigned = matches!(what, Meaning::Unsigned);
    let num = |num, bytes: &[u8]| Cells::Num { num, big: cfg!(target_endian = "big"), bytes: bytes.to_vec(), show };
    let bytes = |v: Vec<&[u8]>| match what {
        Meaning::Show(Show::Decimal(s)) => Cells::Wide(v.iter().map(|b| wide(b)).collect(), s),
        Meaning::Uuid => Cells::Text(v.iter().map(|b| hex(b)).collect()),
        Meaning::Half => num(Num::F32, bytemuck::cast_slice(&v.iter().map(|b| half(b)).collect::<Vec<f32>>())),
        _ => Cells::Text(v.iter().map(|b| std::str::from_utf8(b).map_or_else(|_| hex(b), str::to_owned)).collect()),
    };
    let (cells, n, valid) = match r {
        ColumnReader::BoolColumnReader(r) => {
            let (v, ok) = take(r, opt)?;
            (num(Num::U8, &v.iter().map(|b| *b as u8).collect::<Vec<_>>()), v.len(), ok)
        }
        ColumnReader::Int32ColumnReader(r) => {
            let (v, ok) = take(r, opt)?;
            (num(if unsigned { Num::U32 } else { Num::I32 }, bytemuck::cast_slice(&v)), v.len(), ok)
        }
        ColumnReader::Int64ColumnReader(r) => {
            let (v, ok) = take(r, opt)?;
            (num(if unsigned { Num::U64 } else { Num::I64 }, bytemuck::cast_slice(&v)), v.len(), ok)
        }
        ColumnReader::Int96ColumnReader(r) => {
            // Alte Zeitstempel: Nanosekunden am Tag und julianischer Tag
            let (v, ok) = take(r, opt)?;
            let ns: Vec<i64> = v.iter().map(|v| if v.data().len() == 3 { v.to_nanos() } else { 0 }).collect();
            (Cells::Num { num: Num::I64, big: cfg!(target_endian = "big"), bytes: bytemuck::cast_slice(&ns).to_vec(), show: Show::Time(1_000_000_000) }, v.len(), ok)
        }
        ColumnReader::FloatColumnReader(r) => {
            let (v, ok) = take(r, opt)?;
            (num(Num::F32, bytemuck::cast_slice(&v)), v.len(), ok)
        }
        ColumnReader::DoubleColumnReader(r) => {
            let (v, ok) = take(r, opt)?;
            (num(Num::F64, bytemuck::cast_slice(&v)), v.len(), ok)
        }
        ColumnReader::ByteArrayColumnReader(r) => {
            let (v, ok) = take(r, opt)?;
            let has = |i: usize| ok.as_ref().is_none_or(|o: &Vec<bool>| o[i]);
            (bytes(v.iter().enumerate().map(|(i, b)| if has(i) { b.data() } else { &[][..] }).collect()), v.len(), ok)
        }
        ColumnReader::FixedLenByteArrayColumnReader(r) => {
            let (v, ok) = take(r, opt)?;
            let has = |i: usize| ok.as_ref().is_none_or(|o: &Vec<bool>| o[i]);
            (bytes(v.iter().enumerate().map(|(i, b)| if has(i) { b.data() } else { &[][..] }).collect()), v.len(), ok)
        }
    };
    Ok(Matrix::column(String::new(), cells, n, valid))
}

pub fn write(path: &Path, sink: &mut Sink, notes: &mut Vec<String>, p: &Progress) -> Result<Shape, String> {
    // Eine geöffnete Datei hat nur eine Leseposition. Die Spalten werden aber gleichzeitig gelesen.
    // SAFETY: Die Datei wird nur gelesen, und Windows verhindert das Kürzen einer abgebildeten Datei.
    let map = unsafe { memmap2::Mmap::map(&File::open(path).map_err(err)?) }.map_err(err)?;
    let r = SerializedFileReader::new(bytes::Bytes::from_owner(map)).map_err(|e| format!("Die Parquet-Datei ist nicht lesbar: {e}"))?;
    let meta = r.metadata().file_metadata();
    let schema = meta.schema_descr();
    let all: Vec<usize> = (0..schema.num_columns()).collect();
    // Listen haben je Zeile verschieden viele Werte und passen in keine Spalte.
    let (cols, lists): (Vec<usize>, Vec<usize>) = all.into_iter().partition(|i| schema.column(*i).max_rep_level() == 0);
    let name = |i: &usize| schema.column(*i).path().string();
    if !lists.is_empty() {
        notes.push(format!("Nicht übernommen, weil Listen nicht in eine Tabelle passen: {}", lists.iter().map(name).collect::<Vec<_>>().join(", ")));
    }
    if cols.is_empty() {
        return Err("Die Datei enthält keine Spalten mit einzelnen Werten.".into());
    }
    if cols.iter().any(|i| schema.column(*i).physical_type() == Type::INT96) {
        notes.push("Alte Zeitstempel (INT96) gelten als UTC.".into());
    }
    p.total.store(meta.num_rows().max(0) as u64, Relaxed);
    header(sink, &cols.iter().map(name).collect::<Vec<_>>())?;
    for g in 0..r.num_row_groups() {
        let group = r.get_row_group(g).map_err(err)?;
        let mut left = group.metadata().num_rows().max(0) as usize;
        let mut readers: Vec<_> = cols.iter().map(|i| group.get_column_reader(*i).map(|r| (r, schema.column(*i)))).collect::<Result<_, _>>().map_err(err)?;
        while left > 0 {
            let list = readers.par_iter_mut().map(|(r, c)| column(r, c)).collect::<Result<Vec<_>, _>>()?;
            let n = list[0].rows;
            if n == 0 || n > left || list.iter().any(|m| m.rows != n) {
                return Err("Die Parquet-Datei ist beschädigt: Spalten sind verschieden lang.".into());
            }
            body(sink, &list, n, p)?;
            left -= n;
        }
    }
    Ok(fixed(cols.len()))
}
