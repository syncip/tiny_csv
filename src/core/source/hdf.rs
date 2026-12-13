//! HDF5-Dateien und MATLAB ab Version 7.3, das HDF5 mit eigenen Merkmalen benutzt

use super::mat::{dense, lines, object};
use super::table::{Array, Node, Num, Var};
use super::{CANCELLED, err};
use crate::core::job::Progress;
use hdf5_reader::group::Group;
use hdf5_reader::{Attribute, Dataset, Datatype, Hdf5File, OpenOptions};
use std::collections::HashMap;
use std::path::Path;

const MAGIC: &[u8] = b"\x89HDF\r\n\x1a\n";
const DEPTH_MAX: usize = 64;

/// Vor der Kennung darf ein Vorspann stehen; MATLAB nutzt 512 Byte davon.
pub fn is(head: &[u8]) -> bool {
    [0, 512, 1024, 2048, 4096, 8192].iter().any(|at| head.get(*at..).is_some_and(|h| h.starts_with(MAGIC)))
}

pub fn read(path: &Path, want: Option<&Vec<String>>, p: &Progress) -> Result<Vec<Var>, String> {
    let wide = OpenOptions::default().with_max_read_bytes(usize::MAX);
    let f = Hdf5File::open_with_options(path, wide).map_err(|e| format!("Die Datei ist nicht lesbar: {e}"))?;
    let root = f.root_group().map_err(err)?;
    let (groups, sets) = root.members().map_err(err)?;
    let matlab = groups.iter().any(|g| class(&g.attributes().unwrap_or_default()).is_some())
        || sets.iter().any(|d| class(&d.attributes()).is_some());
    let refs = groups.iter().find(|g| name(g.name()) == "#refs#").map(targets).transpose()?.unwrap_or_default();
    let r = Reader { refs, want, p };
    let sep = if matlab { "." } else { "/" };
    let mut out = vec![];
    for d in &sets {
        r.member(name(d.name()), Target::Set(d), sep, &mut out)?;
    }
    for g in groups.iter().filter(|g| !name(g.name()).starts_with('#')) {
        r.member(name(g.name()), Target::Group(g), sep, &mut out)?;
    }
    // MATLAB zeigt Variablen alphabetisch, ebenso HDF5-Werkzeuge.
    out.sort_by(|a, b| a.part.name.to_lowercase().cmp(&b.part.name.to_lowercase()));
    if let Some(w) = want {
        out.retain(|v| w.contains(&v.part.name));
    }
    Ok(out)
}

fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn attr<'a>(list: &'a [Attribute], name: &str) -> Option<&'a Attribute> {
    list.iter().find(|a| a.name == name)
}

fn class(list: &[Attribute]) -> Option<String> {
    attr(list, "MATLAB_class").and_then(|a| a.read_string().ok()).map(|s| s.trim_end_matches('\0').to_owned())
}

/// Ziele der Verweise, mit denen MATLAB Zellen und Strukturfelder ablegt
#[derive(Default)]
struct Targets {
    sets: HashMap<u64, Dataset>,
    groups: HashMap<u64, Group>,
}

fn targets(g: &Group) -> Result<Targets, String> {
    let (groups, sets) = g.members().map_err(err)?;
    Ok(Targets { sets: sets.into_iter().map(|d| (d.address(), d)).collect(), groups: groups.into_iter().map(|g| (g.address(), g)).collect() })
}

enum Target<'a> {
    Set(&'a Dataset),
    Group(&'a Group),
}

struct Reader<'a> {
    refs: Targets,
    want: Option<&'a Vec<String>>,
    p: &'a Progress,
}

impl Reader<'_> {
    fn member(&self, name: &str, t: Target<'_>, sep: &str, out: &mut Vec<Var>) -> Result<(), String> {
        let mine = |w: &Vec<String>| w.iter().any(|n| n.strip_prefix(name).is_some_and(|r| r.is_empty() || r.starts_with(['.', '{', '/'])));
        if !self.want.is_none_or(mine) {
            return Ok(());
        }
        // Eine unlesbare Variable darf die übrigen nicht verdecken.
        let node = match self.node(&t, 0) {
            Err(e) if e == CANCELLED => return Err(e),
            r => r.unwrap_or_else(Node::Other),
        };
        node.flatten(name, sep, out);
        Ok(())
    }

    fn node(&self, t: &Target<'_>, depth: usize) -> Result<Node, String> {
        if self.p.cancelled() {
            return Err(CANCELLED.into());
        }
        if depth > DEPTH_MAX {
            return Err("Zu tief geschachtelt".into());
        }
        match t {
            Target::Group(g) => self.group(g, depth),
            Target::Set(d) => self.set(d, depth),
        }
    }

    fn group(&self, g: &Group, depth: usize) -> Result<Node, String> {
        let attrs = g.attributes().map_err(err)?;
        let (groups, sets) = g.members().map_err(err)?;
        if let Some(rows) = attr(&attrs, "MATLAB_sparse") {
            let rows = rows.read_as_f64().map_err(err)? as usize;
            let get = |n: &str| sets.iter().find(|d| name(d.name()) == n);
            let ints = |n: &str| -> Result<Vec<usize>, String> {
                let Some(d) = get(n) else { return Ok(vec![]) };
                let a = numbers(d, true)?;
                Ok(a.re.chunks_exact(a.num.size()).map(|c| a.num.read(c, a.big).f64() as usize).collect())
            };
            let (ir, jc) = (ints("ir")?, ints("jc")?);
            let cols = jc.len().saturating_sub(1);
            let data = get("data").map(|d| numbers(d, true)).transpose()?;
            let at = |b: &[u8], a: &Array, k: usize| b.get(k * a.num.size()..(k + 1) * a.num.size()).map(|c| a.num.read(c, a.big).f64());
            let re = |k: usize| data.as_ref().and_then(|a| at(&a.re, a, k));
            let im = |k: usize| data.as_ref().and_then(|a| at(a.im.as_ref()?, a, k));
            return dense(&[rows, cols], &ir, &jc, re, data.as_ref().is_some_and(|a| a.im.is_some()).then_some(im));
        }
        if let Some(c) = class(&attrs).filter(|c| c != "struct") {
            return Ok(Node::Other(object(&c)));
        }
        let mut fields = vec![];
        let mut dims = vec![1];
        for d in &sets {
            // Ein Feld eines Strukturfelds ist eine Liste von Verweisen ohne eigene Klasse.
            let list = matches!(d.dtype(), Datatype::Reference { .. }) && class(&d.attributes()).is_none();
            let v = if list {
                dims = shape(d);
                self.follow(d, depth)?
            } else {
                vec![self.node(&Target::Set(d), depth + 1).or_else(soft)?]
            };
            fields.push((name(d.name()).to_owned(), v));
        }
        for g in &groups {
            fields.push((name(g.name()).to_owned(), vec![self.node(&Target::Group(g), depth + 1).or_else(soft)?]));
        }
        Ok(Node::Struct(dims, fields))
    }

    fn follow(&self, d: &Dataset, depth: usize) -> Result<Vec<Node>, String> {
        let b = d.read_native_bytes().map_err(err)?;
        let mut out = vec![];
        for a in b.chunks_exact(d.raw_element_size().map_err(err)?.max(1)) {
            let at = a.get(..8).map_or(0, |a| u64::from_ne_bytes(a.try_into().unwrap()));
            let t = self.refs.sets.get(&at).map(Target::Set).or_else(|| self.refs.groups.get(&at).map(Target::Group));
            out.push(match t {
                Some(t) => self.node(&t, depth + 1).or_else(soft)?,
                None => Node::Other("Verweis ohne Ziel".into()),
            });
        }
        Ok(out)
    }

    fn set(&self, d: &Dataset, depth: usize) -> Result<Node, String> {
        let attrs = d.attributes();
        let class = class(&attrs);
        let what = class.as_deref().unwrap_or("");
        if attr(&attrs, "MATLAB_empty").is_some_and(|a| a.read_as_f64().is_ok_and(|v| v != 0.0)) {
            return Ok(match what {
                "char" => Node::Text(vec![]),
                _ => Node::Num(Array { dims: vec![0, 0], num: Num::F64, big: false, class: what.to_owned(), by_row: false, re: vec![], im: None }),
            });
        }
        match what {
            "cell" => return Ok(Node::Cell(shape(d), self.follow(d, depth)?)),
            "char" => {
                let a = numbers(d, true)?;
                let units: Vec<u16> = a.re.chunks_exact(a.num.size()).map(|c| a.num.read(c, a.big).f64() as u16).collect();
                let text: Vec<char> = char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}')).collect();
                return Ok(Node::Text(lines(&text, &a.dims)));
            }
            "" | "double" | "single" | "logical" | "int8" | "uint8" | "int16" | "uint16" | "int32" | "uint32" | "int64" | "uint64" => {}
            c => return Ok(Node::Other(object(c))),
        }
        if attr(&attrs, "MATLAB_object_decode").is_some() {
            return Ok(Node::Other(object(what)));
        }
        if matches!(d.dtype(), Datatype::String { .. } | Datatype::VarLen { .. }) {
            return d.read_strings().map(Node::Text).map_err(|_| "Listen verschiedener Länge passen nicht in eine Tabelle.".into());
        }
        let mut a = numbers(d, self.want.is_some())?;
        if what.is_empty() {
            // Ohne MATLAB gilt die Reihenfolge, wie sie in der Datei steht.
            a.dims.reverse();
            a.by_row = true;
        } else {
            a.class = what.to_owned();
        }
        Ok(Node::Num(a))
    }
}

fn soft(e: String) -> Result<Node, String> {
    if e == CANCELLED { Err(e) } else { Ok(Node::Other(e)) }
}

/// Dimensionen in der Reihenfolge von MATLAB, also umgekehrt zur Datei
fn shape(d: &Dataset) -> Vec<usize> {
    d.shape().iter().rev().map(|n| *n as usize).collect()
}

fn scalar(t: &Datatype) -> Option<Num> {
    Some(match t {
        Datatype::FixedPoint { size, signed, .. } => match (size, signed) {
            (1, true) => Num::I8,
            (1, false) => Num::U8,
            (2, true) => Num::I16,
            (2, false) => Num::U16,
            (4, true) => Num::I32,
            (4, false) => Num::U32,
            (8, true) => Num::I64,
            (8, false) => Num::U64,
            _ => return None,
        },
        Datatype::FloatingPoint { size: 4, .. } => Num::F32,
        Datatype::FloatingPoint { size: 8, .. } => Num::F64,
        Datatype::Enum { base, .. } => return scalar(base),
        _ => return None,
    })
}

fn numbers(d: &Dataset, load: bool) -> Result<Array, String> {
    let big = cfg!(target_endian = "big");
    let data = || if load { d.read_native_bytes().map_err(err) } else { Ok(vec![]) };
    let array = |num: Num, re, im| Array { dims: shape(d), num, big, class: num.name().into(), by_row: false, re, im };
    if let Some(n) = scalar(d.dtype()) {
        return Ok(array(n, data()?, None));
    }
    // Komplexe Zahlen liegen als Paar aus Real- und Imaginärteil.
    if let Datatype::Compound { fields, .. } = d.dtype() {
        if let [a, b] = &fields[..] {
            let pair = (a.name.starts_with('r'), b.name.starts_with('i'), scalar(&a.datatype), scalar(&b.datatype));
            if let (true, true, Some(n), Some(m)) = pair {
                if n == m {
                    let (raw, step) = (data()?, d.raw_element_size().map_err(err)?.max(1));
                    let pick = |at: u32| raw.chunks_exact(step).flat_map(|c| c[at as usize..at as usize + n.size()].iter().copied()).collect::<Vec<u8>>();
                    return Ok(array(n, pick(a.byte_offset), Some(pick(b.byte_offset))));
                }
            }
        }
    }
    Err("Dieser Datentyp wird nicht unterstützt.".into())
}
