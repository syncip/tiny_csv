//! Kleine Formelsprache für berechnete Spalten, z. B. `([Kraft] - 1,5) * 9.81`.

use std::f64::consts::PI;

#[derive(Clone, Debug)]
pub enum Expr {
    Num(f64),
    /// Index in `Formula::cols`
    Col(usize),
    Row,
    Neg(Box<Expr>),
    Bin(u8, Box<Expr>, Box<Expr>),
    Fn1(fn(f64) -> f64, Box<Expr>),
    Fn2(fn(f64, f64) -> f64, Box<Expr>, Box<Expr>),
}

const FN1: &[(&str, fn(f64) -> f64)] = &[
    ("abs", f64::abs),
    ("sqrt", f64::sqrt),
    ("wurzel", f64::sqrt),
    ("sin", f64::sin),
    ("cos", f64::cos),
    ("tan", f64::tan),
    ("exp", f64::exp),
    ("ln", f64::ln),
    ("log", f64::log10),
    ("round", f64::round),
    ("runden", f64::round),
];
const FN2: &[(&str, fn(f64, f64) -> f64)] = &[("atan2", f64::atan2), ("min", f64::min), ("max", f64::max)];

#[derive(Debug)]
pub struct Formula {
    pub expr: Expr,
    pub cols: Vec<usize>,
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    names: &'a dyn Fn(&str) -> Option<usize>,
    cols: Vec<usize>,
    depth: usize,
}

pub fn parse(src: &str, names: &dyn Fn(&str) -> Option<usize>) -> Result<Formula, String> {
    let mut p = Parser { s: src.as_bytes(), i: 0, names, cols: vec![], depth: 0 };
    let expr = p.sum()?;
    p.skip_ws();
    if p.i < p.s.len() {
        return Err(format!("Unerwartetes Zeichen an Position {}", p.i + 1));
    }
    Ok(Formula { expr, cols: p.cols })
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while self.s.get(self.i).is_some_and(u8::is_ascii_whitespace) {
            self.i += 1;
        }
    }

    fn eat(&mut self, set: &[u8]) -> Option<u8> {
        self.skip_ws();
        let c = *self.s.get(self.i).filter(|c| set.contains(c))?;
        self.i += 1;
        Some(c)
    }

    fn sum(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > 100 {
            return Err("Formel ist zu tief verschachtelt".into());
        }
        let mut a = self.product()?;
        while let Some(op) = self.eat(b"+-") {
            a = Expr::Bin(op, Box::new(a), Box::new(self.product()?));
        }
        self.depth -= 1;
        Ok(a)
    }

    fn product(&mut self) -> Result<Expr, String> {
        let mut a = self.unary()?;
        while let Some(op) = self.eat(b"*/") {
            a = Expr::Bin(op, Box::new(a), Box::new(self.unary()?));
        }
        Ok(a)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        let mut neg = false;
        while let Some(c) = self.eat(b"+-") {
            neg ^= c == b'-';
        }
        let mut a = self.atom()?;
        if self.eat(b"^").is_some() {
            self.depth += 1;
            if self.depth > 100 {
                return Err("Formel ist zu tief verschachtelt".into());
            }
            a = Expr::Bin(b'^', Box::new(a), Box::new(self.unary()?));
            self.depth -= 1;
        }
        Ok(if neg { Expr::Neg(Box::new(a)) } else { a })
    }

    fn close(&mut self) -> Result<(), String> {
        self.eat(b")").map(|_| ()).ok_or_else(|| "Schließende Klammer fehlt".into())
    }

    fn atom(&mut self) -> Result<Expr, String> {
        self.skip_ws();
        let rest = &self.s[self.i..];
        match rest.first() {
            None => Err("Formel ist unvollständig".into()),
            Some(b'(') => {
                self.i += 1;
                let e = self.sum()?;
                self.close()?;
                Ok(e)
            }
            Some(b'[') => {
                let n = rest.iter().position(|&b| b == b']').ok_or("] fehlt")?;
                let name = String::from_utf8_lossy(&rest[1..n]).into_owned();
                self.i += n + 1;
                let c = (self.names)(&name).ok_or_else(|| format!("Spalte „{name}“ gibt es nicht"))?;
                let known = self.cols.iter().position(|&x| x == c);
                Ok(Expr::Col(known.unwrap_or_else(|| {
                    self.cols.push(c);
                    self.cols.len() - 1
                })))
            }
            Some(b) if b.is_ascii_digit() || *b == b'.' => self.number(),
            Some(b) if b.is_ascii_alphabetic() => self.call(),
            Some(_) => Err(format!("Unerwartetes Zeichen an Position {}", self.i + 1)),
        }
    }

    /// Punkt und Komma sind Dezimaltrenner; Argumente trennt ein Semikolon.
    fn number(&mut self) -> Result<Expr, String> {
        let rest = &self.s[self.i..];
        let mut n = 0;
        while let Some(&b) = rest.get(n) {
            let is_e = |b: u8| matches!(b, b'e' | b'E');
            let exp = is_e(b) && rest.get(n + 1).is_some_and(|c| c.is_ascii_digit() || b"+-".contains(c));
            let sign = b"+-".contains(&b) && n > 0 && is_e(rest[n - 1]);
            if !(b.is_ascii_digit() || b == b'.' || b == b',' || exp || sign) {
                break;
            }
            n += 1;
        }
        let t = String::from_utf8_lossy(&rest[..n]).replace(',', ".");
        self.i += n;
        t.parse().map(Expr::Num).map_err(|_| format!("Ungültige Zahl „{t}“"))
    }

    fn call(&mut self) -> Result<Expr, String> {
        let rest = &self.s[self.i..];
        let n = rest.iter().take_while(|b| b.is_ascii_alphanumeric()).count();
        let name = String::from_utf8_lossy(&rest[..n]).to_lowercase();
        self.i += n;
        match name.as_str() {
            "pi" => return Ok(Expr::Num(PI)),
            "zeile" => return Ok(Expr::Row),
            _ => {}
        }
        let f1 = FN1.iter().find(|f| f.0 == name);
        let f2 = FN2.iter().find(|f| f.0 == name);
        if f1.is_none() && f2.is_none() {
            return Err(format!("Unbekannt: „{name}“. Spaltennamen gehören in [ ]."));
        }
        self.eat(b"(").ok_or_else(|| format!("Nach „{name}“ fehlt ("))?;
        let a = Box::new(self.sum()?);
        let e = if let Some(f) = f2 {
            self.eat(b";").ok_or_else(|| format!("„{name}“ braucht zwei Werte, getrennt durch Semikolon"))?;
            Expr::Fn2(f.1, a, Box::new(self.sum()?))
        } else {
            Expr::Fn1(f1.unwrap().1, a)
        };
        self.close()?;
        Ok(e)
    }
}

impl Expr {
    pub fn eval(&self, row: usize, cols: &[Vec<f64>]) -> f64 {
        match self {
            Expr::Num(v) => *v,
            Expr::Col(c) => cols[*c][row],
            Expr::Row => (row + 1) as f64,
            Expr::Neg(a) => -a.eval(row, cols),
            Expr::Bin(op, a, b) => {
                let (a, b) = (a.eval(row, cols), b.eval(row, cols));
                match op {
                    b'+' => a + b,
                    b'-' => a - b,
                    b'*' => a * b,
                    b'/' => a / b,
                    _ => a.powf(b),
                }
            }
            Expr::Fn1(f, a) => f(a.eval(row, cols)),
            Expr::Fn2(f, a, b) => f(a.eval(row, cols), b.eval(row, cols)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rechnen() {
        let names = |n: &str| ["a", "b"].iter().position(|x| *x == n);
        let ev = |s: &str| {
            parse(s, &names).map(|f| {
                let data = [3.0, 4.0];
                let cols: Vec<_> = f.cols.iter().map(|&c| vec![data[c]]).collect();
                f.expr.eval(0, &cols)
            })
        };
        assert_eq!(ev("1+2*3"), Ok(7.0));
        assert_eq!(ev("-2^2"), Ok(-4.0));
        assert_eq!(ev("2^-1"), Ok(0.5));
        assert_eq!(ev("sqrt([a]^2+[b]^2)"), Ok(5.0));
        assert_eq!(ev("([b]-1,5)*2"), Ok(5.0));
        assert_eq!(ev("max([a];[b])"), Ok(4.0));
        assert_eq!(ev("1e3 + zeile"), Ok(1001.0));
        for bad in ["[x]+1", "max(1)", "1+", "(1", "foo(1)", "1 2"] {
            assert!(ev(bad).is_err(), "{bad}");
        }
        assert!(ev(&"(".repeat(5000)).is_err());
        assert!(ev(&"2^".repeat(5000)).is_err());
    }
}
