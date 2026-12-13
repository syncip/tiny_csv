//! Schnelle Textsuche auf Rohbytes, ohne Rücksicht auf Groß- und Kleinschreibung.

use super::detect::{Enc, encode};
use memchr::{memchr2, memmem};

/// Ein Suchtext, wie er in der Datei stehen müsste
pub struct Pattern {
    low: Vec<u8>,
    /// Ohne Buchstaben genügt die exakte Suche.
    exact: Option<memmem::Finder<'static>>,
    /// Stelle des seltensten Buchstabens
    rare: usize,
}

impl Pattern {
    /// Jede Zelle, deren Text `text` enthält, enthält auch dieses Muster. Umgekehrt muss das nicht gelten.
    pub fn new(text: &str, enc: Enc) -> Self {
        // Anführungszeichen stehen in der Datei verdoppelt; dann zählt das längste Stück dazwischen.
        let part = text.split('"').max_by_key(|p| p.len()).filter(|p| !p.is_empty()).unwrap_or("\"");
        let mut low = vec![];
        encode(part, enc, &mut low);
        low.make_ascii_lowercase();
        let letters = || low.iter().enumerate().filter(|(_, b)| b.is_ascii_lowercase());
        let rank = |b: u8| b"qxjzvkwypbgfmcdulhrsotnaie".iter().position(|r| *r == b).unwrap();
        let rare = letters().min_by_key(|(_, b)| rank(**b)).map(|l| l.0);
        let exact = rare.is_none().then(|| memmem::Finder::new(&low).into_owned());
        Self { rare: rare.unwrap_or(0), exact, low }
    }

    /// Anfang des nächsten Vorkommens ab `from`
    pub fn find(&self, hay: &[u8], from: usize) -> Option<usize> {
        if let Some(f) = &self.exact {
            return Some(from + f.find(hay.get(from..)?)?);
        }
        let (b, n) = (self.low[self.rare], self.low.len());
        let mut at = from + self.rare;
        loop {
            let p = at + memchr2(b, b.to_ascii_uppercase(), hay.get(at..)?)?;
            let start = p - self.rare;
            if hay.get(start..start + n)?.eq_ignore_ascii_case(&self.low) {
                return Some(start);
            }
            at = p + 1;
        }
    }
}

/// Mehrere Suchtexte auf einmal
pub struct Patterns(Vec<Pattern>);

impl Patterns {
    pub fn new<'a>(texts: impl Iterator<Item = &'a str>, enc: Enc) -> Self {
        Self(texts.map(|t| Pattern::new(t, enc)).collect())
    }

    pub fn any(&self, hay: &[u8]) -> bool {
        self.0.iter().any(|p| p.find(hay, 0).is_some())
    }

    /// Nummern aller Felder mit einem Vorkommen, aufsteigend. `offs` sind die Feldanfänge.
    pub fn fields(&self, line: &[u8], offs: &[u32], out: &mut Vec<usize>) {
        out.clear();
        for p in &self.0 {
            let mut at = 0;
            while let Some(s) = p.find(line, at) {
                let i = offs.partition_point(|o| *o as usize <= s) - 1;
                out.push(i);
                // Weiter im nächsten Feld
                match offs.get(i + 1) {
                    Some(o) if (*o as usize) < line.len() => at = *o as usize,
                    _ => break,
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }
}

/// Kommt `text` in einem kurzen Feld vor?
#[inline]
pub fn in_field(field: &[u8], text: &[u8]) -> bool {
    let Some(first) = text.first().map(u8::to_ascii_lowercase) else { return true };
    field.len() >= text.len()
        && field.windows(text.len()).any(|w| w[0].to_ascii_lowercase() == first && w[1..].eq_ignore_ascii_case(&text[1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn findet_alle_felder() {
        let line = b"-999;1,5;Fehler;-999,0;\"a\"\"b\";FEHLER;x-99;9";
        let offs = crate::core::parse::split_offsets(line, b';');
        let find = |t: &[&str]| {
            let mut out = vec![];
            Patterns::new(t.iter().copied(), Enc::Utf8).fields(line, &offs, &mut out);
            out
        };
        assert_eq!(find(&["-999"]), [0, 3]);
        assert_eq!(find(&["fehler"]), [2, 5]);
        assert_eq!(find(&["9", "Fehler"]), [0, 2, 3, 5, 6, 7]);
        assert_eq!(find(&["a\"b"]), [4]);
        assert_eq!(find(&["\""]), [4]);
        assert!(find(&["nichts", "0000"]).is_empty());
        assert!(in_field(b"AbC", b"bc") && !in_field(b"AbC", b"abcd") && !in_field(b"", b"a"));
        assert_eq!(Pattern::new("µ", Enc::Cp1252).find(b"x\xB5", 0), Some(1));
    }
}
