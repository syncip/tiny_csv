//! MATLAB-Dateien bis Version 7. Ab 7.3 steckt HDF5 darin, siehe `hdf`.
//!
//! Aufbau: Kopf mit 128 Byte, danach je Variable ein Element aus Kennung, Länge und Inhalt. Version 7
//! packt jedes Element einzeln mit zlib.

use super::table::{Array, Node, Num, Var};
use super::{CANCELLED, err};
use crate::core::job::Progress;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

/// Dünn besetzte Matrizen werden nur bis zu dieser Größe voll ausgeschrieben.
const DENSE_MAX: usize = 50_000_000;
/// So tief dürfen Strukturen geschachtelt sein. Schützt vor beschädigten Dateien.
const DEPTH_MAX: usize = 64;

pub fn is(head: &[u8], ext: bool) -> bool {
    let v5 = head.len() >= 128 && matches!(&head[126..128], b"IM" | b"MI") && head.starts_with(b"MATLAB");
    v5 || ext && v4_head(head).is_some()
}

/// Einstieg: Version 4 hat keine Kennung, deshalb muss der Kopf der ersten Variablen stimmig sein.
pub fn read(path: &Path, want: Option<&Vec<String>>, p: &Progress) -> Result<Vec<Var>, String> {
    let f = File::open(path).map_err(err)?;
    p.total.store(f.metadata().map_err(err)?.len(), Relaxed);
    let mut r = BufReader::with_capacity(1 << 20, f);
    let mut head = vec![0; 128];
    let n = fill(&mut r, &mut head).map_err(err)?;
    let mut out = vec![];
    if is(&head[..n], false) {
        v5(r, &head, want, p, &mut out)?;
    } else {
        drop(r);
        v4(BufReader::with_capacity(1 << 20, File::open(path).map_err(err)?), want, p, &mut out)?;
    }
    if let Some(w) = want {
        out.retain(|v| w.contains(&v.part.name));
    }
    Ok(out)
}

fn fill(r: &mut impl Read, b: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < b.len() {
        match r.read(&mut b[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

fn skip(r: &mut impl Read, n: u64) -> Result<(), String> {
    io::copy(&mut r.by_ref().take(n), &mut io::sink()).map_err(err).map(|_| ())
}

/// Liest genau `n` Bytes. Der Speicher wächst mit, damit eine falsche Längenangabe ihn nicht sprengt.
fn bytes(r: &mut impl Read, n: u64) -> Result<Vec<u8>, String> {
    let mut v = Vec::with_capacity(n.min(64 << 20) as usize);
    let got = r.by_ref().take(n).read_to_end(&mut v).map_err(err)?;
    if (got as u64) < n { Err("Die MATLAB-Datei ist unvollständig oder beschädigt.".into()) } else { Ok(v) }
}

/// Gehört die Wurzel zu einer gewählten Variablen wie `s.kanal.werte` oder `liste{2}`?
fn wanted(root: &str, want: Option<&Vec<String>>) -> bool {
    want.is_some_and(|w| w.iter().any(|n| n.strip_prefix(root).is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '{']))))
}

// ---- Version 5 bis 7 -----------------------------------------------------------------

struct Tag {
    ty: u32,
    len: u64,
    /// Kurze Elemente tragen ihren Inhalt in der Kennung.
    small: Option<[u8; 4]>,
}

struct In<'a, R> {
    r: R,
    big: bool,
    /// Zahlen laden oder nur überspringen?
    load: bool,
    want: Option<&'a Vec<String>>,
}

fn v5(mut r: impl Read, head: &[u8], want: Option<&Vec<String>>, p: &Progress, out: &mut Vec<Var>) -> Result<(), String> {
    let big = &head[126..128] == b"MI";
    loop {
        if p.cancelled() {
            return Err(CANCELLED.into());
        }
        let mut t = [0; 8];
        if fill(&mut r, &mut t).map_err(err)? < 8 {
            return Ok(());
        }
        let word = |i: usize| {
            let b = t[i..i + 4].try_into().unwrap();
            if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) }
        };
        let (ty, len) = (word(0), word(4) as u64);
        let mut part = r.by_ref().take(len);
        match ty {
            15 => {
                let z = BufReader::with_capacity(256 << 10, flate2::read::ZlibDecoder::new(&mut part));
                let mut i = In { r: z, big, load: false, want };
                let t = i.tag()?;
                if t.ty == 14 {
                    root(&mut i, t.len, out)?;
                }
            }
            14 => root(&mut In { r: &mut part, big, load: false, want }, len, out)?,
            _ => {}
        }
        // Den Rest der Variablen überspringen; gepackte Elemente haben keine Füllbytes.
        let pad = if ty == 15 { 0 } else { len.wrapping_neg() % 8 };
        skip(&mut part, u64::MAX)?;
        skip(&mut r, pad)?;
        p.add(8 + len + pad);
    }
}

fn root<R: Read>(i: &mut In<'_, R>, len: u64, out: &mut Vec<Var>) -> Result<(), String> {
    let Some((name, node)) = i.matrix(len, true, 0)? else { return Ok(()) };
    // Ohne Namen steht hier nur der Anhang mit den MATLAB-Objekten.
    if !name.is_empty() {
        node.flatten(&name, ".", out);
    }
    Ok(())
}

fn num(ty: u32) -> Option<Num> {
    Some(match ty {
        1 => Num::I8,
        2 | 16 => Num::U8,
        3 => Num::I16,
        4 | 17 => Num::U16,
        5 => Num::I32,
        6 | 18 => Num::U32,
        7 => Num::F32,
        9 => Num::F64,
        12 => Num::I64,
        13 => Num::U64,
        _ => return None,
    })
}

const CLASSES: [&str; 15] =
    ["cell", "struct", "object", "char", "sparse", "double", "single", "int8", "uint8", "int16", "uint16", "int32", "uint32", "int64", "uint64"];

impl<R: Read> In<'_, R> {
    fn word(&self, b: &[u8]) -> u32 {
        let b = b[..4].try_into().unwrap();
        if self.big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) }
    }

    fn tag(&mut self) -> Result<Tag, String> {
        let b = bytes(&mut self.r, 8)?;
        let (a, n) = (self.word(&b), self.word(&b[4..]));
        Ok(if a >> 16 != 0 {
            Tag { ty: a & 0xFFFF, len: ((a >> 16) as u64).min(4), small: Some(b[4..8].try_into().unwrap()) }
        } else {
            Tag { ty: a, len: n as u64, small: None }
        })
    }

    /// Inhalt eines Elements samt Füllbytes; `load` = false überspringt ihn.
    fn content(&mut self, t: &Tag, load: bool) -> Result<Vec<u8>, String> {
        if let Some(s) = t.small {
            return Ok(s[..t.len as usize].to_vec());
        }
        let pad = t.len.wrapping_neg() % 8;
        let v = if load {
            bytes(&mut self.r, t.len)?
        } else {
            skip(&mut self.r, t.len)?;
            vec![]
        };
        skip(&mut self.r, pad)?;
        Ok(v)
    }

    fn element(&mut self) -> Result<(u32, Vec<u8>), String> {
        let t = self.tag()?;
        Ok((t.ty, self.content(&t, true)?))
    }

    fn values(&mut self, load: bool) -> Result<(Num, Vec<u8>), String> {
        let t = self.tag()?;
        let n = num(t.ty).ok_or("Unbekannter Zahlentyp in der MATLAB-Datei.")?;
        Ok((n, self.content(&t, load)?))
    }

    fn ints(&self, n: Num, b: &[u8]) -> Vec<usize> {
        b.chunks_exact(n.size()).map(|c| n.read(c, self.big).f64() as usize).collect()
    }

    /// Eine Variable. `None`: Sie ist an dieser Stelle nicht gefragt.
    fn matrix(&mut self, len: u64, top: bool, depth: usize) -> Result<Option<(String, Node)>, String> {
        if len == 0 {
            return Ok(Some((String::new(), self.array(vec![0, 0], Num::F64, "double", vec![], None))));
        }
        if depth > DEPTH_MAX {
            return Err("Die MATLAB-Datei ist zu tief geschachtelt.".into());
        }
        let (_, flags) = self.element()?;
        if flags.len() < 4 {
            return Err("Die MATLAB-Datei ist beschädigt.".into());
        }
        let flags = self.word(&flags);
        let (class, complex, logical) = ((flags & 0xFF) as usize, flags & 0x800 != 0, flags & 0x200 != 0);
        // Neuere Objekte wie Tabellen haben keine Größe, dafür den Namen ihrer Klasse.
        if class == 17 {
            let mut t = || Ok::<_, String>(String::from_utf8_lossy(&self.element()?.1).into_owned());
            let (name, _, class) = (t()?, t()?, t()?);
            self.rest_of_object()?;
            return Ok(Some((name, Node::Other(object(&class)))));
        }
        let (n, dims) = self.element()?;
        let dims = self.ints(num(n).unwrap_or(Num::I32), &dims);
        let name = String::from_utf8_lossy(&self.element()?.1).into_owned();
        if top {
            self.load = wanted(&name, self.want);
            if !self.load && self.want.is_some() {
                return Ok(None);
            }
        }
        let count = dims.iter().try_fold(1usize, |a, d| a.checked_mul(*d)).ok_or("Die MATLAB-Datei ist beschädigt.")?;
        // Beim bloßen Auflisten kann eine große Variable ungelesen bleiben.
        let peek = top && self.want.is_none();
        Ok(Some((name, match class {
            1 => {
                let mut list = vec![];
                for _ in 0..count {
                    list.push(self.child(depth)?);
                }
                Node::Cell(dims, list)
            }
            2 | 3 => {
                if class == 3 {
                    self.element()?;
                }
                let width = self.element()?.1;
                let width = if width.len() >= 4 { self.word(&width) as usize } else { 32 }.max(1);
                let names = self.element()?.1;
                let field = |b: &[u8]| String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or(b)).into_owned();
                let mut fields: Vec<(String, Vec<Node>)> = names.chunks_exact(width).map(|n| (field(n), vec![])).collect();
                for _ in 0..if fields.is_empty() { 0 } else { count } {
                    for f in &mut fields {
                        f.1.push(self.child(depth)?);
                    }
                }
                Node::Struct(dims, fields)
            }
            4 => {
                let (ty, b) = self.element()?;
                Node::Text(lines(&self.chars(ty, &b), &dims))
            }
            5 => self.sparse(&dims, complex)?,
            6..=15 => {
                let class = if logical { "logical" } else { CLASSES[class - 1] };
                let (n, re) = if peek { (Num::F64, vec![]) } else { self.values(self.load)? };
                let im = if peek { complex.then(Vec::new) } else if complex { Some(self.values(self.load)?) .map(|v| v.1) } else { None };
                self.array(dims, n, class, re, im)
            }
            16 => {
                self.child(depth)?;
                Node::Other("Funktionen lassen sich nicht als Tabelle zeigen.".into())
            }
            _ => return Err("Unbekannte Klasse in der MATLAB-Datei.".into()),
        })))
    }

    fn child(&mut self, depth: usize) -> Result<Node, String> {
        let t = self.tag()?;
        if t.ty != 14 {
            return Err("Die MATLAB-Datei ist beschädigt.".into());
        }
        let n = self.matrix(t.len, false, depth + 1)?;
        Ok(n.map_or_else(|| Node::Other(String::new()), |n| n.1))
    }

    /// Objekte verweisen mit einer kleinen Matrix auf den Anhang der Datei.
    fn rest_of_object(&mut self) -> Result<(), String> {
        let t = self.tag()?;
        self.content(&t, false).map(|_| ())
    }

    fn array(&self, dims: Vec<usize>, num: Num, class: &str, re: Vec<u8>, im: Option<Vec<u8>>) -> Node {
        Node::Num(Array { dims, num, big: self.big, class: class.to_owned(), by_row: false, re, im })
    }

    fn chars(&self, ty: u32, b: &[u8]) -> Vec<char> {
        match num(ty).map(Num::size) {
            Some(1) => String::from_utf8_lossy(b).chars().collect(),
            Some(4) => b.as_chunks::<4>().0.iter().map(|c| char::from_u32(self.word(c)).unwrap_or('?')).collect(),
            _ => {
                let units = b.as_chunks::<2>().0.iter().map(|c| if self.big { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) });
                char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}')).collect()
            }
        }
    }

    fn sparse(&mut self, dims: &[usize], complex: bool) -> Result<Node, String> {
        let (n, b) = self.values(true)?;
        let ir = self.ints(n, &b);
        let (n, b) = self.values(true)?;
        let jc = self.ints(n, &b);
        let (n, b) = self.values(true)?;
        let im = if complex { Some(self.values(true)?) } else { None };
        dense(dims, &ir, &jc, |k| b.get(k * n.size()..(k + 1) * n.size()).map(|c| n.read(c, self.big).f64()), im.map(|(n, b)| {
            let big = self.big;
            move |k: usize| b.get(k * n.size()..(k + 1) * n.size()).map(|c| n.read(c, big).f64())
        }))
    }
}

pub(super) fn object(class: &str) -> String {
    let how = match class {
        "table" | "timetable" => "Wandle sie in MATLAB mit table2struct(T,'ToScalar',true) in ein struct um.",
        "string" => "Wandle sie in MATLAB mit cellstr() um.",
        "datetime" => "Wandle sie in MATLAB mit posixtime() oder datenum() um.",
        "duration" => "Wandle sie in MATLAB mit seconds() um.",
        _ => "Speichere die Werte in MATLAB als Zahlen oder struct.",
    };
    format!("MATLAB legt Objekte der Klasse „{class}“ nur intern ab. {how}")
}

/// Zeichenmatrix in Zeilen; MATLAB legt sie spaltenweise ab.
pub(super) fn lines(c: &[char], dims: &[usize]) -> Vec<String> {
    let n = dims.first().copied().unwrap_or(0);
    if n <= 1 {
        return if c.is_empty() { vec![] } else { vec![c.iter().collect()] };
    }
    (0..n.min(c.len())).map(|r| c.iter().skip(r).step_by(n).collect::<String>().trim_end().to_owned()).collect()
}

/// Schreibt eine dünn besetzte Matrix voll aus.
pub(super) fn dense<F: Fn(usize) -> Option<f64>, G: Fn(usize) -> Option<f64>>(dims: &[usize], ir: &[usize], jc: &[usize], re: F, im: Option<G>) -> Result<Node, String> {
    let (rows, cols) = (dims.first().copied().unwrap_or(0), dims.iter().skip(1).product::<usize>());
    if rows.checked_mul(cols).is_none_or(|n| n > DENSE_MAX) {
        return Ok(Node::Other("Dünn besetzt und voll ausgeschrieben zu groß".into()));
    }
    let put = |f: &dyn Fn(usize) -> Option<f64>| -> Result<Vec<u8>, String> {
        let mut v = vec![0f64; rows * cols];
        for c in 0..cols {
            let (Some(&a), Some(&b)) = (jc.get(c), jc.get(c + 1)) else { return Err("Die MATLAB-Datei ist beschädigt.".into()) };
            for k in a..b.min(ir.len()) {
                let at = ir[k];
                if let (true, Some(x)) = (at < rows, f(k)) {
                    v[c * rows + at] = x;
                }
            }
        }
        Ok(v.iter().flat_map(|v| v.to_le_bytes()).collect())
    };
    let a = Array {
        dims: vec![rows, cols],
        num: Num::F64,
        big: false,
        class: "sparse".into(),
        by_row: false,
        re: put(&re)?,
        im: im.as_ref().map(|f| put(f)).transpose()?,
    };
    Ok(Node::Num(a))
}

// ---- Version 4 -----------------------------------------------------------------------

struct Head4 {
    big: bool,
    num: Num,
    text: bool,
    rows: usize,
    cols: usize,
    complex: bool,
    name: usize,
}

fn v4_head(b: &[u8]) -> Option<Head4> {
    let word = |i: usize, big: bool| {
        let b = b.get(i * 4..i * 4 + 4)?.try_into().ok()?;
        Some(if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) })
    };
    let big = word(0, false)? > 4052;
    let t = word(0, big)?;
    let (m, o, p, kind) = (t / 1000, t / 100 % 10, t / 10 % 10, t % 10);
    let num = [Num::F64, Num::F32, Num::I32, Num::I16, Num::U16, Num::U8].get(p as usize).copied()?;
    let (rows, cols, complex, name) = (word(1, big)? as usize, word(2, big)? as usize, word(3, big)?, word(4, big)? as usize);
    let fine = m == big as u32 && o == 0 && kind <= 2 && complex <= 1 && (2..=64).contains(&name);
    let label = b.get(20..20 + name)?;
    let named = label.last() == Some(&0) && label[0].is_ascii_alphabetic() && label[..name - 1].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_');
    (fine && named && kind != 2).then_some(Head4 { big, num, text: kind == 1, rows, cols, complex: complex == 1, name })
}

fn v4(mut r: impl Read, want: Option<&Vec<String>>, p: &Progress, out: &mut Vec<Var>) -> Result<(), String> {
    loop {
        if p.cancelled() {
            return Err(CANCELLED.into());
        }
        let mut b = vec![0; 20];
        let n = fill(&mut r, &mut b).map_err(err)?;
        if n == 0 {
            return Ok(());
        }
        let len = |big: bool| if big { u32::from_be_bytes(b[16..20].try_into().unwrap()) } else { u32::from_le_bytes(b[16..20].try_into().unwrap()) };
        let len = len(false).min(len(true)).min(64);
        b.extend(bytes(&mut r, len as u64)?);
        let h = v4_head(&b).ok_or("Die MATLAB-Datei (Version 4) enthält Variablen, die sich nicht lesen lassen.")?;
        let name = String::from_utf8_lossy(&b[20..20 + h.name - 1]).into_owned();
        let size = (h.rows as u64).checked_mul(h.cols as u64).and_then(|n| n.checked_mul(h.num.size() as u64)).ok_or("Die MATLAB-Datei ist beschädigt.")?;
        let load = h.text || wanted(&name, want);
        let mut part = || if load { bytes(&mut r, size) } else { skip(&mut r, size).map(|_| vec![]) };
        let re = part()?;
        let im = if h.complex { Some(part()?) } else { None };
        p.add(20 + h.name as u64 + size * (1 + h.complex as u64));
        let dims = vec![h.rows, h.cols];
        let node = if h.text {
            let c: Vec<char> = re.chunks_exact(h.num.size()).map(|c| char::from_u32(h.num.read(c, h.big).f64() as u32).unwrap_or('?')).collect();
            Node::Text(lines(&c, &dims))
        } else {
            let class = if h.num == Num::F64 { "double" } else { h.num.name() };
            Node::Num(Array { dims, num: h.num, big: h.big, class: class.into(), by_row: false, re, im })
        };
        node.flatten(&name, ".", out);
    }
}
