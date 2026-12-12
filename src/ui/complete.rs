//! Formelfeld mit Vorschlägen für Spaltennamen und Funktionen.

use crate::core::calc::{HELP, Names, letters};
use crate::core::doc::Document;
use eframe::egui::{self, Align2, CompletionPopup, Context, Id, RectAlign, Response, Suggestion, TextEdit, Ui};
use std::sync::Arc;

const MAX: usize = 100;

/// Was gerade getippt wird: ein Spaltenname nach `[` oder ein Wort.
#[derive(PartialEq, Debug)]
struct Typed<'a> {
    start: usize,
    text: &'a str,
    bracket: bool,
}

/// Findet den angefangenen Namen am Ende von `head`; `tail` ist der Rest hinter der Schreibmarke.
fn typed<'a>(head: &'a str, tail: &str) -> Option<Typed<'a>> {
    if let Some(p) = head.rfind('[').filter(|p| !head[*p..].contains(']')) {
        // Steht die Marke in einem fertigen Namen, gibt es nichts zu ergänzen.
        let closed = tail.find(']').is_some_and(|c| !tail[..c].contains('['));
        return (!closed).then(|| Typed { start: p, text: head[p + 1..].trim_start(), bracket: true });
    }
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
    if tail.chars().next().is_some_and(word) {
        return None;
    }
    let start = head.char_indices().rev().take_while(|(_, c)| word(*c)).last()?.0;
    let text = &head[start..];
    let alpha = text.bytes().take_while(u8::is_ascii_alphabetic).count();
    let cell = (1..=3).contains(&alpha) && alpha < text.len() && text[alpha..].bytes().all(|b| b.is_ascii_digit());
    let name = text.starts_with(char::is_alphabetic) && text.chars().count() > 1;
    (name && !cell).then_some(Typed { start, text, bracket: false })
}

/// Passende Einträge: Alle getippten Teile müssen vorkommen, Treffer am Wortanfang stehen vorn.
fn search(names: &[String], query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    let parts: Vec<&str> = query.split_whitespace().collect();
    let mut hits: Vec<(u8, usize)> = vec![];
    for (i, n) in names.iter().enumerate() {
        let n = n.to_lowercase();
        if !parts.iter().all(|p| n.contains(p)) {
            continue;
        }
        let rank = parts.first().map_or(0, |p| {
            let at_word = n.match_indices(p).any(|(k, _)| !n[..k].ends_with(char::is_alphanumeric));
            if n.starts_with(p) {
                0
            } else if at_word {
                1
            } else {
                2
            }
        });
        hits.push((rank, i));
    }
    hits.sort();
    hits.into_iter().take(MAX).map(|h| h.1).collect()
}

fn suggest(names: &[String], head: &str, tail: &str) -> Vec<Suggestion> {
    let Some(t) = typed(head, tail) else { return vec![] };
    // Der Vorschlag ersetzt alles vor der Marke, deshalb gehört der Anfang dazu.
    let before = &head[..t.start];
    let mut out = vec![];
    if !t.bracket {
        let low = t.text.to_lowercase();
        for (f, hint) in HELP.iter().flat_map(|g| g.1) {
            let name = f.split('(').next().unwrap_or(f);
            if name.to_lowercase().starts_with(&low) && f.contains('(') {
                out.push(Suggestion::new(format!("{before}{name}(")).content((*f).to_owned()).description(*hint));
            }
        }
    }
    for i in search(names, t.text) {
        out.push(Suggestion::new(format!("{before}[{}]", names[i])).content(names[i].clone()).description(letters(i)));
    }
    out
}

/// Spaltennamen der Datei, neu gebildet nur nach Änderungen.
fn names(ctx: &Context, d: &Document) -> Arc<Vec<String>> {
    let id = Id::unique(("spaltennamen", d.id));
    let now = (d.stamp, d.view.n_cols());
    let old: Option<((u64, usize), Arc<Vec<String>>)> = ctx.data(|m| m.get_temp(id));
    if let Some((_, n)) = old.filter(|o| o.0 == now) {
        return n;
    }
    let n = Arc::new(Names::new(&d.view).keys);
    ctx.data_mut(|m| m.insert_temp(id, (now, n.clone())));
    n
}

/// Einzeiliges Feld. Ohne `always` gibt es Vorschläge nur, wenn der Text mit `=` beginnt.
pub fn formula_edit(ui: &mut Ui, id: Id, text: &mut String, width: f32, d: &Document, always: bool) -> Response {
    let ctx = ui.ctx().clone();
    let edit = TextEdit::singleline(text).desired_width(width).margin(egui::Margin::symmetric(6, 4)).font(egui::TextStyle::Monospace);
    let align = RectAlign { parent: Align2::LEFT_BOTTOM, child: Align2::LEFT_TOP };
    let popup = CompletionPopup::new(id).word_boundary(|_| false).align(align).max_height(260.0);
    let out = popup.show(ui, edit, |q| {
        if !always && !q.text.starts_with('=') {
            return vec![];
        }
        suggest(&names(&ctx, d), q.word, &q.text[q.word.len()..])
    });
    out.text_edit.response.response
}

/// Setzt die Schreibmarke ans Ende und holt die Eingabe in das Feld.
pub fn focus_end(ctx: &Context, id: Id, text: &str) {
    let mut s = TextEdit::load_state(ctx, id).unwrap_or_default();
    let end = egui::text::CCursor::new(text.chars().count());
    s.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
    s.store(ctx, id);
    ctx.memory_mut(|m| m.request_focus(id));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vorschlaege_fuer_namen_und_funktionen() {
        let names: Vec<String> = ["Messung.Sensor_unten.Position", "Messung.Kraft (links)", "Rahmen Kraft", "Überkraft"].map(String::from).into();
        let get = |head: &str, tail: &str| suggest(&names, head, tail).into_iter().map(|s| s.insert).collect::<Vec<_>>();
        assert_eq!(get("=2 * [kraft", ""), ["=2 * [Messung.Kraft (links)]", "=2 * [Rahmen Kraft]", "=2 * [Überkraft]"]);
        assert_eq!(get("[kraft li", ""), ["[Messung.Kraft (links)]"], "Teile in beliebiger Folge");
        assert_eq!(get("[", "").len(), 4);
        assert_eq!(get("=MAX([A]) - sensor", ""), ["=MAX([A]) - [Messung.Sensor_unten.Position]"]);
        assert_eq!(get("=mitt", ""), ["=MITTELWERT("]);
        for (head, tail) in [("=B12", ""), ("=[Rahmen Kraft]", ""), ("=[Rah", "men Kraft]"), ("=12", ""), ("=MA", "X([A])"), ("", "")] {
            assert!(get(head, tail).is_empty(), "{head}|{tail}");
        }
    }
}
