//! Virtuelle Tabelle: gezeichnet werden nur sichtbare Zellen.

use crate::core::calc::{Target, letters};
use crate::core::detect::Kind;
use crate::core::doc::Document;
use crate::core::view::ColSrc;
use eframe::egui::{self, Align2, Color32, CursorIcon, Event, FontId, Id, Key, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::collections::HashMap;
use std::ops::Range;

pub const ROW_H: f32 = 21.0;
const HEAD_H: f32 = 40.0;
const BAR: f32 = 12.0;
const DEFAULT_W: f32 = 96.0;
/// Obergrenze für Zwischenablage und Löschen; darüber ist der Export der richtige Weg.
const MAX_CELLS: u64 = 2_000_000;

pub type Cell = (u64, usize);

pub enum Action {
    /// Bereich als Heatmap zeigen
    Heatmap(Range<u64>, Range<usize>),
    PlotY(Range<usize>),
    PlotX(ColSrc),
    Formula(usize),
    Message(String),
    /// Spalte filtern
    Filter(usize),
    /// Einlesemenü, auf Wunsch mit dieser Spalte
    Import(Option<usize>),
    /// Einheit dieser Spalten festlegen
    Units(Range<usize>),
    /// Kopf- oder Datenzeile wurde umgesetzt
    Reparsed,
    Error(String),
}

struct EditState {
    cell: Cell,
    text: String,
    fresh: bool,
}

#[derive(Default)]
pub struct TableState {
    top: f64,
    left: f32,
    widths: HashMap<ColSrc, f32>,
    pub anchor: Cell,
    pub cursor: Cell,
    edit: Option<EditState>,
    reveal: bool,
    kinds: HashMap<ColSrc, Kind>,
    kinds_rev: u64,
    focused_once: bool,
    /// Erste Zelle beim Auswählen eines Formelbezugs
    pick: Option<Cell>,
    sized: bool,
    /// Letzte Zeile, bis zu der gerade ausgefüllt werden soll
    fill: Option<u64>,
    #[cfg(test)]
    pub corner: Pos2,
}

impl TableState {
    pub fn editing(&self) -> bool {
        self.edit.is_some()
    }

    /// Öffnet den Zelleneditor mit Formel oder Inhalt.
    fn start_edit(&mut self, doc: &Document, cell: Cell) {
        let text = doc.cell_formula(cell.0, cell.1).map_or_else(|| doc.view.cell(cell.0, cell.1), |f| f.0);
        self.edit = Some(EditState { cell, text, fresh: true });
    }

    pub fn go_to(&mut self, c: Cell) {
        self.anchor = c;
        self.cursor = c;
        self.reveal = true;
    }

    /// Ausgewählte Zeilen und Spalten.
    pub fn selection(&self) -> (Range<u64>, Range<usize>) {
        let (a, b) = (self.anchor, self.cursor);
        (a.0.min(b.0)..a.0.max(b.0) + 1, a.1.min(b.1)..a.1.max(b.1) + 1)
    }

    fn width(&self, doc: &Document, c: usize) -> f32 {
        self.widths.get(&doc.view.col_src(c)).copied().unwrap_or(DEFAULT_W)
    }

    fn selected_text(&self, doc: &Document) -> Option<String> {
        let (rows, cols) = self.selection();
        if (rows.end - rows.start).saturating_mul(cols.len() as u64) > MAX_CELLS {
            return None;
        }
        let mut s = String::new();
        for r in rows {
            for (i, c) in cols.clone().enumerate() {
                if i > 0 {
                    s.push('\t');
                }
                let t = doc.view.cell(r, c);
                if t.contains(['\t', '\n', '"']) {
                    s += &format!("\"{}\"", t.replace('"', "\"\""));
                } else {
                    s += &t;
                }
            }
            s += "\r\n";
        }
        Some(s)
    }

    fn paste(&mut self, doc: &mut Document, text: &str) -> Option<String> {
        let (rows, cols) = self.selection();
        let lines: Vec<Vec<String>> = split_clipboard(text);
        let (nr, nc) = (doc.view.n_rows(), doc.view.n_cols());
        // Ein einzelner Wert füllt die ganze Auswahl.
        if let ([line], true) = (&lines[..], rows.end - rows.start > 1 || cols.len() > 1) {
            if let [v] = &line[..] {
                if (rows.end - rows.start).saturating_mul(cols.len() as u64) > MAX_CELLS {
                    return Some("Auswahl ist zu groß. Nutze Suchen und Ersetzen oder eine Formel.".into());
                }
                let v = v.clone();
                doc.set_cells(rows.flat_map(|r| cols.clone().map(move |c| (r, c))).map(|(r, c)| (r, c, v.clone())));
                return None;
            }
        }
        let clipped = rows.start + lines.len() as u64 > nr || lines.iter().any(|l| cols.start + l.len() > nc);
        let (r0, c0) = (rows.start, cols.start);
        let cells = lines.into_iter().enumerate().flat_map(|(i, l)| l.into_iter().enumerate().map(move |(j, t)| (r0 + i as u64, c0 + j, t)));
        doc.set_cells(cells.filter(|c| c.0 < nr && c.1 < nc));
        clipped.then(|| "Eingefügte Daten ragten über die Tabelle hinaus und wurden abgeschnitten.".into())
    }
}

/// Schreibt eine Eingabe in die Zelle; mit `=` beginnt eine Formel.
pub fn commit(doc: &mut Document, cell: Cell, text: String) -> Result<(), String> {
    if text.len() > 1 && text.starts_with('=') {
        if doc.cell_formula(cell.0, cell.1).is_some_and(|f| f.0 == text) {
            return Ok(());
        }
        return doc.set_formula(cell.0, cell.1, &text);
    }
    doc.set_cells([(cell.0, cell.1, text)]);
    Ok(())
}

/// Erwartet die Formel an dieser Stelle einen Bezug?
fn wants_ref(text: &str) -> bool {
    text.starts_with('=') && text.trim_end().ends_with(|c| "=+-*/^(;:<>".contains(c))
}

/// Zerlegt tabulatorgetrennten Text aus Excel und Co., auch mit Anführungszeichen.
fn split_clipboard(text: &str) -> Vec<Vec<String>> {
    let mut rows = vec![vec![String::new()]];
    let mut it = text.chars().peekable();
    let mut quoted = false;
    while let Some(c) = it.next() {
        let cell = rows.last_mut().unwrap().last_mut().unwrap();
        match c {
            '"' if quoted && it.peek() == Some(&'"') => {
                it.next();
                cell.push('"');
            }
            '"' if quoted => quoted = false,
            '"' if cell.is_empty() => quoted = true,
            '\t' if !quoted => rows.last_mut().unwrap().push(String::new()),
            '\n' if !quoted => rows.push(vec![String::new()]),
            '\r' if !quoted => {}
            c => cell.push(c),
        }
    }
    if rows.len() > 1 && rows.last().is_some_and(|r| r.len() == 1 && r[0].is_empty()) {
        rows.pop();
    }
    rows
}

fn scrollbar(ui: &Ui, id: Id, track: Rect, horizontal: bool, pos: f64, page: f64, total: f64) -> Option<f64> {
    if total <= page {
        return None;
    }
    let len = if horizontal { track.width() } else { track.height() };
    let handle = ((page / total) as f32 * len).max(28.0).min(len);
    let max = total - page;
    let off = (pos / max).clamp(0.0, 1.0) as f32 * (len - handle);
    let r = ui.interact(track, id, Sense::click_and_drag());
    let rect = if horizontal {
        Rect::from_min_size(track.min + vec2(off, 2.0), vec2(handle, track.height() - 4.0))
    } else {
        Rect::from_min_size(track.min + vec2(2.0, off), vec2(track.width() - 4.0, handle))
    };
    let vis = ui.style().interact(&r);
    ui.painter().rect_filled(rect, 4.0, vis.fg_stroke.color.gamma_multiply(if r.hovered() || r.dragged() { 0.6 } else { 0.3 }));
    let p = r.interact_pointer_pos()?;
    let along = |p: Pos2| if horizontal { p.x - track.min.x } else { p.y - track.min.y };
    // Beim Anfassen den Griff nicht springen lassen.
    let grab = ui.data_mut(|d| {
        if r.drag_started() || r.clicked() {
            let g = along(p) - off;
            let g = if (0.0..=handle).contains(&g) { g } else { handle / 2.0 };
            d.insert_temp(id, g);
        }
        d.get_temp::<f32>(id).unwrap_or(handle / 2.0)
    });
    Some(((along(p) - grab) / (len - handle).max(1.0)).clamp(0.0, 1.0) as f64 * max)
}

pub fn show(ui: &mut Ui, doc: &mut Document, st: &mut TableState) -> Vec<Action> {
    let mut actions = vec![];
    let full = ui.available_rect_before_wrap();
    let id = ui.scope_id().with(("tabelle", doc.id));
    let font = FontId::proportional(13.0);
    let (n_rows, n_cols) = (doc.view.n_rows(), doc.view.n_cols());
    let gutter = (n_rows.max(100).ilog10() as f32 + 1.0) * 8.0 + 18.0;
    let body = Rect::from_min_max(full.min + vec2(gutter, HEAD_H), full.max - vec2(BAR, BAR));
    let resp = ui.interact(body, id, Sense::click_and_drag());
    if !st.focused_once {
        st.focused_once = true;
        resp.request_focus();
    }
    // Anfangsbreite nach Inhalt der ersten Zeilen; sehr breite Dateien behalten die Standardbreite.
    if !st.sized && n_rows > doc.view.fmt.data_start && n_cols > 0 {
        st.sized = true;
        for c in 0..n_cols.min(200) {
            let first = doc.view.fmt.data_start;
            let longest = (first..(first + 20).min(n_rows)).map(|r| doc.view.cell(r, c).chars().count()).max().unwrap_or(0);
            let w = (longest as f32 * 7.0).max((doc.view.col_name(c).chars().count() + doc.view.col_unit(c).chars().count() + 3) as f32 * 7.4) + 20.0;
            st.widths.insert(doc.view.col_src(c), w.clamp(DEFAULT_W.min(80.0), 320.0));
        }
    }
    if st.kinds_rev != doc.stamp {
        st.kinds.clear();
        st.kinds_rev = doc.stamp;
    }

    let lefts: Vec<f32> = std::iter::once(0.0)
        .chain((0..n_cols).scan(0.0, |x, c| {
            *x += st.width(doc, c);
            Some(*x)
        }))
        .collect();
    let total_w = *lefts.last().unwrap();
    let page = (body.height() / ROW_H) as f64;

    if st.reveal {
        st.reveal = false;
        let (r, c) = st.cursor;
        if (r as f64) < st.top {
            st.top = r as f64;
        } else if r as f64 + 1.0 > st.top + page {
            st.top = r as f64 + 1.0 - page;
        }
        if let (Some(&a), Some(&b)) = (lefts.get(c), lefts.get(c + 1)) {
            if a < st.left {
                st.left = a;
            } else if b > st.left + body.width() {
                st.left = b - body.width();
            }
        }
    }
    if ui.rect_contains_pointer(full) {
        let d = ui.input(|i| i.smooth_scroll_delta());
        st.top -= (d.y / ROW_H) as f64;
        st.left -= d.x;
    }
    let vbar = Rect::from_min_max(pos2(body.max.x, body.min.y), pos2(full.max.x, body.max.y));
    let hbar = Rect::from_min_max(pos2(body.min.x, body.max.y), pos2(body.max.x, full.max.y));
    if let Some(p) = scrollbar(ui, id.with("v"), vbar, false, st.top, page, n_rows as f64) {
        st.top = p.round();
    }
    if let Some(p) = scrollbar(ui, id.with("h"), hbar, true, st.left as f64, body.width() as f64, total_w as f64) {
        st.left = p as f32;
    }
    st.top = st.top.clamp(0.0, (n_rows as f64 - page).max(0.0));
    st.left = st.left.clamp(0.0, (total_w - body.width()).max(0.0));

    let (top, left) = (st.top, st.left);
    let first_row = st.top.floor() as u64;
    let rows = first_row..(first_row + page.ceil() as u64 + 1).min(n_rows);
    let first_col = lefts.partition_point(|&x| x <= st.left).saturating_sub(1);
    let last_col = lefts.partition_point(|&x| x < st.left + body.width()).min(n_cols);
    let cols = first_col..last_col;
    let y_of = |r: u64| body.min.y + ((r as f64 - top) * ROW_H as f64) as f32;
    let x_of = |c: usize| body.min.x + lefts[c.min(n_cols)] - left;
    let cell_rect = |r: u64, c: usize| Rect::from_min_max(pos2(x_of(c), y_of(r)), pos2(x_of(c + 1), y_of(r) + ROW_H));
    let hit = |p: Pos2| -> Cell {
        let r = (top + ((p.y - body.min.y) / ROW_H) as f64).clamp(0.0, n_rows.saturating_sub(1) as f64) as u64;
        let c = lefts.partition_point(|&x| x <= p.x - body.min.x + left).saturating_sub(1);
        (r, c.min(n_cols.saturating_sub(1)))
    };

    // ---- Zeichnen ------------------------------------------------------------------
    let vis = ui.visuals().clone();
    let text = vis.text_color();
    let weak = vis.weak_text_color();
    let line = Stroke::new(1.0, vis.widgets.noninteractive.bg_stroke.color.gamma_multiply(0.6));
    let colors = super::kit::of(ui);
    let accent = colors.accent;
    let painter = ui.painter_at(full);
    let bp = ui.painter_at(body);
    let (sel_r, sel_c) = st.selection();
    let fmt = doc.view.fmt.clone();
    let formulas: std::collections::HashSet<Target> = doc.view.calcs.iter().map(|c| c.target).collect();

    for r in rows.clone() {
        let y = y_of(r);
        let special = if Some(r) == fmt.header_row {
            Some(accent.gamma_multiply(0.2))
        } else if Some(r) == fmt.unit_row {
            Some(accent.gamma_multiply(0.1))
        } else if r < fmt.data_start {
            Some(vis.faint_bg_color)
        } else {
            None
        };
        if let Some(c) = special {
            bp.rect_filled(Rect::from_min_max(pos2(body.min.x, y), pos2(body.max.x, y + ROW_H)), 0.0, c);
        }
    }
    if n_rows > 0 && n_cols > 0 {
        let a = cell_rect(sel_r.start, sel_c.start);
        let y1 = y_of(sel_r.end);
        let sel = Rect::from_min_max(a.min, pos2(x_of(sel_c.end), y1)).intersect(body.expand(4.0));
        if sel.is_positive() {
            bp.rect_filled(sel, 0.0, accent.gamma_multiply(0.1));
            bp.rect_stroke(sel, 0.0, Stroke::new(1.5, accent), egui::StrokeKind::Inside);
        }
    }
    let galley = |s: &str, color: Color32, w: f32| {
        let clean: String = s.chars().take(300).map(|c| if c == '\n' || c == '\r' { '↵' } else { c }).collect();
        let mut job = egui::text::LayoutJob::simple_singleline(clean, font.clone(), color);
        job.wrap = egui::text::TextWrapping::truncate_at_width((w - 12.0).max(4.0));
        ui.fonts_mut(|f| f.layout_job(job))
    };
    for r in rows.clone() {
        let meta = r < fmt.table_top();
        for c in cols.clone() {
            let rect = cell_rect(r, c);
            let s = doc.view.cell(r, c);
            let cell = doc.view.row_src(r).map(|s| Target::Cell(s, doc.view.cell_col(r, c)));
            let formula = !formulas.is_empty() && cell.is_some_and(|t| formulas.contains(&t));
            if s.is_empty() && !formula && !doc.view.is_edited(r, c) {
                continue;
            }
            if formula {
                bp.rect_filled(rect.shrink(1.0), 0.0, accent.gamma_multiply(0.08));
            } else if doc.view.is_edited(r, c) {
                let t = rect.right_top();
                bp.add(egui::Shape::convex_polygon(vec![t, t - vec2(6.0, 0.0), t + vec2(0.0, 6.0)], vis.warn_fg_color, Stroke::NONE));
            }
            let src = doc.view.col_src(c);
            let kind = *st.kinds.entry(src).or_insert_with(|| doc.view.kind(c));
            // Metadaten dürfen in leere Nachbarzellen hineinlaufen.
            let mut w = rect.width();
            if meta {
                let mut k = c + 1;
                while k < n_cols && w < 700.0 && doc.view.cell(r, k).is_empty() {
                    w += st.width(doc, k);
                    k += 1;
                }
            }
            let g = galley(&s, if meta && !formula || doc.view.is_invalid(r, c, &s, kind) { weak } else { text }, w);
            let right = formula || !meta && kind != Kind::Text && r >= fmt.data_start;
            let x = if right { rect.max.x - 6.0 - g.size().x } else { rect.min.x + 6.0 };
            let clip = Rect::from_min_max(rect.min, pos2(rect.min.x + w, rect.max.y)).intersect(body);
            bp.with_clip_rect(clip).galley(pos2(x, rect.center().y - g.size().y / 2.0), g, text);
        }
        bp.hline(body.x_range(), y_of(r) + ROW_H, line);
    }
    for c in cols.clone() {
        bp.vline(x_of(c + 1), body.min.y..=y_of(rows.end).min(body.max.y), line);
    }

    // Zeilennummern
    let gutter_rect = Rect::from_min_max(pos2(full.min.x, body.min.y), pos2(body.min.x, body.max.y));
    let gp = ui.painter_at(gutter_rect);
    gp.rect_filled(gutter_rect, 0.0, vis.faint_bg_color);
    for r in rows.clone() {
        let on = sel_r.contains(&r);
        if on {
            gp.rect_filled(Rect::from_min_size(pos2(gutter_rect.min.x, y_of(r)), vec2(gutter, ROW_H)), 0.0, accent.gamma_multiply(0.18));
        }
        gp.hline(gutter_rect.x_range(), y_of(r) + ROW_H, line);
        gp.text(
            pos2(gutter_rect.center().x, y_of(r) + ROW_H / 2.0),
            Align2::CENTER_CENTER,
            r + 1,
            FontId::proportional(11.5),
            if on { accent } else { weak },
        );
    }
    let gr = ui.interact(gutter_rect, id.with("zeilen"), Sense::click_and_drag());
    if let Some(p) = gr.interact_pointer_pos().filter(|_| n_cols > 0) {
        let r = hit(p).0;
        if gr.clicked() || gr.drag_started() || (gr.secondary_clicked() && !sel_r.contains(&r)) {
            let shift = ui.input(|i| i.modifiers.shift);
            st.anchor = (if shift { st.anchor.0 } else { r }, 0);
        }
        if !gr.secondary_clicked() || !sel_r.contains(&r) {
            st.cursor = (r, n_cols - 1);
        }
        resp.request_focus();
    }

    // Spaltenköpfe
    let head = Rect::from_min_max(pos2(body.min.x, full.min.y), pos2(body.max.x, body.min.y));
    painter.rect_filled(Rect::from_min_max(full.min, pos2(full.max.x, body.min.y)), 0.0, vis.faint_bg_color);
    let hp = ui.painter_at(head);
    for c in cols.clone() {
        let rect = Rect::from_min_max(pos2(x_of(c), head.min.y), pos2(x_of(c + 1), head.max.y));
        if sel_c.contains(&c) {
            hp.rect_filled(rect, 0.0, accent.gamma_multiply(0.18));
        }
        let unit = doc.view.col_unit(c);
        let fx = if matches!(doc.view.col_src(c), ColSrc::Virt(k) if formulas.contains(&Target::Col(k))) { " · fx" } else { "" };
        let ink = if sel_c.contains(&c) { accent } else { weak };
        hp.with_clip_rect(rect.intersect(head)).text(
            pos2(rect.center().x, rect.min.y + 9.0),
            Align2::CENTER_CENTER,
            format!("{}{fx}", letters(c)),
            FontId::proportional(11.5),
            ink,
        );
        let name = doc.view.col_name(c);
        let title = if unit.is_empty() { name } else { format!("{name} [{unit}]") };
        let bold = super::kit::bold(13.0);
        let title = super::kit::clip(ui, &title, rect.width() - 12.0, bold.clone(), true);
        hp.text(pos2(rect.min.x + 6.0, rect.min.y + 28.5), Align2::LEFT_CENTER, title, bold, text);
        hp.vline(rect.max.x, rect.y_range(), line);
    }
    hp.hline(head.x_range(), head.min.y + 18.0, line);
    painter.hline(full.x_range(), body.min.y, Stroke::new(1.0, vis.widgets.noninteractive.bg_stroke.color));
    let hr = ui.interact(head, id.with("kopf"), Sense::click_and_drag());
    if let Some(p) = hr.interact_pointer_pos().filter(|_| n_rows > 0 && n_cols > 0) {
        let c = hit(p).1;
        let shift = ui.input(|i| i.modifiers.shift);
        if hr.secondary_clicked() {
            if !(sel_c.contains(&c) && sel_r.end - sel_r.start == n_rows) {
                (st.anchor, st.cursor) = ((0, c), (n_rows - 1, c));
            }
        } else {
            if (hr.clicked() || hr.drag_started()) && !shift {
                st.anchor = (0, c);
            }
            st.anchor.0 = 0;
            st.cursor = (n_rows - 1, c);
        }
        resp.request_focus();
    }
    // Spaltenbreite ziehen (liegt über dem Kopf)
    for c in cols.clone() {
        let x = x_of(c + 1);
        let grip = Rect::from_min_max(pos2(x - 4.0, head.min.y), pos2(x + 4.0, head.max.y)).intersect(head);
        if !grip.is_positive() {
            continue;
        }
        let g = ui.interact(grip, id.with(("breite", c)), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeHorizontal);
        let src = doc.view.col_src(c);
        if g.dragged() {
            let w = (st.width(doc, c) + g.drag_delta().x).clamp(30.0, 900.0);
            st.widths.insert(src, w);
        }
        if g.double_clicked() {
            let widest = rows.clone().filter(|&r| r >= fmt.table_top()).map(|r| doc.view.cell(r, c).chars().count()).max();
            let name = doc.view.col_name(c).chars().count();
            st.widths.insert(src, (widest.unwrap_or(0).max(name) as f32 * 7.8 + 16.0).clamp(40.0, 600.0));
        }
    }

    // ---- Maus ----------------------------------------------------------------------
    if n_rows == 0 || n_cols == 0 {
        return actions;
    }
    // Während eine Formel einen Bezug erwartet, wählt die Maus Zellen für die Formel aus.
    let picking = st.edit.as_ref().is_some_and(|e| wants_ref(&e.text));
    if picking {
        if let Some(p) = resp.interact_pointer_pos() {
            let c = hit(p);
            if resp.drag_started() || resp.clicked() {
                st.pick = Some(hit(ui.input(|i| i.pointer.press_origin()).unwrap_or(p)));
            }
            if let (Some(a), true) = (st.pick, resp.clicked() || resp.drag_stopped()) {
                let name = |c: Cell| format!("{}{}", letters(c.1), c.0 + 1);
                let (lo, hi) = ((a.0.min(c.0), a.1.min(c.1)), (a.0.max(c.0), a.1.max(c.1)));
                if let Some(e) = &mut st.edit {
                    e.text += &if lo == hi { name(lo) } else { format!("{}:{}", name(lo), name(hi)) };
                    e.fresh = true;
                }
                st.pick = None;
            }
        }
    } else if let Some(p) = resp.interact_pointer_pos() {
        let c = hit(p);
        let shift = ui.input(|i| i.modifiers.shift);
        let inside = sel_r.contains(&c.0) && sel_c.contains(&c.1);
        if resp.drag_started_by(egui::PointerButton::Primary) {
            let o = ui.input(|i| i.pointer.press_origin()).unwrap_or(p);
            st.anchor = hit(o);
            st.cursor = c;
        } else if resp.dragged_by(egui::PointerButton::Primary) {
            st.cursor = c;
            let over = |v: f32, lo: f32, hi: f32| (v - hi).max(0.0) - (lo - v).max(0.0);
            let dy = over(p.y, body.min.y, body.max.y);
            st.top += (dy * 0.05) as f64;
            st.left += over(p.x, body.min.x, body.max.x) * 0.3;
            if dy != 0.0 {
                ui.ctx().request_repaint();
            }
        } else if resp.clicked() || (resp.secondary_clicked() && !inside) {
            st.cursor = c;
            if !shift {
                st.anchor = c;
            }
        }
        resp.request_focus();
        if resp.double_clicked() {
            st.start_edit(doc, c);
        }
    }
    // Ausfüllkästchen an der unteren rechten Ecke der Auswahl
    let corner = pos2(x_of(sel_c.end), y_of(sel_r.end));
    #[cfg(test)]
    {
        st.corner = corner;
    }
    let room = sel_r.end < n_rows && st.edit.is_none() && doc.ready();
    if room && (st.fill.is_some() || body.contains(corner - vec2(2.0, 2.0))) {
        let grip = Rect::from_center_size(corner - vec2(1.0, 1.0), vec2(13.0, 13.0));
        let g = ui.interact(grip, id.with("ausfuellen"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::Crosshair);
        if let Some(p) = g.interact_pointer_pos().filter(|_| g.dragged()) {
            st.fill = Some(hit(p).0.max(sel_r.end - 1));
            let dy = (p.y - body.max.y).max(0.0) - (body.min.y - p.y).max(0.0);
            if dy != 0.0 {
                st.top += (dy * 0.05) as f64;
                ui.ctx().request_repaint();
            }
        }
        if let Some(to) = st.fill {
            let area = Rect::from_min_max(pos2(x_of(sel_c.start), y_of(sel_r.end)), pos2(x_of(sel_c.end), y_of(to + 1)));
            if area.is_positive() {
                bp.rect_filled(area, 0.0, accent.gamma_multiply(0.06));
                bp.rect_stroke(area, 0.0, Stroke::new(1.0, accent), egui::StrokeKind::Inside);
            }
        }
        bp.rect(
            Rect::from_center_size(corner - vec2(1.0, 1.0), vec2(8.0, 8.0)),
            0.0,
            accent,
            Stroke::new(1.0, vis.extreme_bg_color),
            egui::StrokeKind::Inside,
        );
        let end = if g.double_clicked() { Some(n_rows) } else { st.fill.filter(|_| g.drag_stopped()).map(|r| r + 1) };
        if let Some(end) = end.filter(|e| *e > sel_r.end) {
            fill(doc, st, end, &mut actions);
        }
        if !g.dragged() {
            st.fill = None;
        }
        g.on_hover_text("Ziehen: nach unten ausfüllen\nDoppelklick: bis zur letzten Zeile ausfüllen");
    }
    for r in [&resp, &gr, &hr] {
        r.context_menu(|ui| menu(ui, doc, st, &mut actions));
    }

    // ---- Zelleneditor --------------------------------------------------------------
    if let Some(mut e) = st.edit.take() {
        let rect = cell_rect(e.cell.0, e.cell.1);
        let rect = Rect::from_min_size(rect.min, vec2(rect.width().max(if e.text.starts_with('=') { 460.0 } else { 160.0 }), ROW_H)).intersect(body);
        let edit_id = id.with("edit");
        let r = ui
            .scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                super::complete::formula_edit(ui, edit_id, &mut e.text, rect.width(), doc, false)
            })
            .inner;
        if e.fresh {
            super::complete::focus_end(ui.ctx(), r.id, &e.text);
            e.fresh = false;
        }
        let (enter, tab, esc) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Tab), i.key_pressed(Key::Escape)));
        if esc {
            resp.request_focus();
        } else if picking && !enter && !tab && (r.lost_focus() || ui.rect_contains_pointer(body)) {
            // Die Maus zeigt gerade auf Zellen: offen lassen.
            st.edit = Some(e);
        } else if r.lost_focus() || enter || tab {
            if let Err(m) = commit(doc, e.cell, e.text.clone()) {
                actions.push(Action::Error(m));
                // Mit Enter bleibt die Formel zum Verbessern offen.
                e.fresh = true;
                st.edit = Some(e);
                return actions;
            }
            if enter {
                st.go_to(((e.cell.0 + 1).min(n_rows - 1), e.cell.1));
            } else if tab {
                st.go_to((e.cell.0, (e.cell.1 + 1).min(n_cols - 1)));
            }
            resp.request_focus();
        } else {
            st.edit = Some(e);
        }
        return actions;
    }

    // ---- Tastatur ------------------------------------------------------------------
    if resp.has_focus() {
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(resp.id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: false })
        });
        keyboard(ui, doc, st, page as u64, &mut actions);
    }
    actions
}

fn keyboard(ui: &Ui, doc: &mut Document, st: &mut TableState, page: u64, actions: &mut Vec<Action>) {
    let (n_rows, n_cols) = (doc.view.n_rows(), doc.view.n_cols());
    let events = ui.input(|i| i.filtered_events(&egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: false }));
    for ev in events {
        match ev {
            Event::Copy | Event::Cut => match st.selected_text(doc) {
                Some(t) => {
                    ui.ctx().copy_text(t);
                    if matches!(ev, Event::Cut) {
                        clear(doc, st);
                    }
                }
                None => actions.push(Action::Message("Auswahl ist zu groß für die Zwischenablage. Nutze „Exportieren“.".into())),
            },
            Event::Paste(t) => actions.extend(st.paste(doc, &t).map(Action::Message)),
            Event::Text(t) if !t.trim().is_empty() => {
                st.edit = Some(EditState { cell: st.cursor, text: t, fresh: true });
            }
            Event::Key { key, pressed: true, modifiers: m, .. } => {
                let (r, c) = st.cursor;
                let ctrl = m.command;
                let to = match key {
                    Key::ArrowUp => (if ctrl { 0 } else { r.saturating_sub(1) }, c),
                    Key::ArrowDown => (if ctrl { n_rows - 1 } else { r + 1 }, c),
                    Key::ArrowLeft => (r, if ctrl { 0 } else { c.saturating_sub(1) }),
                    Key::ArrowRight => (r, if ctrl { n_cols - 1 } else { c + 1 }),
                    Key::PageUp => (r.saturating_sub(page), c),
                    Key::PageDown => (r + page, c),
                    Key::Home => (if ctrl { 0 } else { r }, 0),
                    Key::End => (if ctrl { n_rows - 1 } else { r }, n_cols - 1),
                    Key::Tab => (r, if m.shift { c.saturating_sub(1) } else { c + 1 }),
                    Key::A if ctrl => {
                        (st.anchor, st.cursor) = ((0, 0), (n_rows - 1, n_cols - 1));
                        continue;
                    }
                    Key::D if ctrl => {
                        let (rows, cols) = st.selection();
                        if let Err(m) = doc.fill_down(rows, cols) {
                            actions.push(Action::Error(m));
                        }
                        continue;
                    }
                    Key::Enter | Key::F2 => {
                        st.start_edit(doc, (r, c));
                        continue;
                    }
                    Key::Delete | Key::Backspace => {
                        if !clear(doc, st) {
                            actions.push(Action::Message("Auswahl ist zu groß. Lösche stattdessen ganze Zeilen oder Spalten.".into()));
                        }
                        continue;
                    }
                    _ => continue,
                };
                st.cursor = (to.0.min(n_rows - 1), to.1.min(n_cols - 1));
                if !m.shift || key == Key::Tab {
                    st.anchor = st.cursor;
                }
                st.reveal = true;
            }
            _ => {}
        }
    }
}

/// Überträgt die unterste Zeile der Auswahl bis vor Zeile `end`.
fn fill(doc: &mut Document, st: &mut TableState, end: u64, actions: &mut Vec<Action>) {
    let (rows, cols) = st.selection();
    match doc.fill_down(rows.end - 1..end, cols.clone()) {
        Ok(()) => {
            // Die aktive Zelle bleibt oben, damit die Ansicht nicht springt.
            (st.cursor, st.anchor) = ((rows.start, cols.start), (end - 1, cols.end - 1));
            actions.push(Action::Message(format!("Bis Zeile {} ausgefüllt.", super::app::thousands(end))));
        }
        Err(m) => actions.push(Action::Error(m)),
    }
}

fn clear(doc: &mut Document, st: &TableState) -> bool {
    let (rows, cols) = st.selection();
    if (rows.end - rows.start).saturating_mul(cols.len() as u64) > MAX_CELLS {
        return false;
    }
    doc.set_cells(rows.flat_map(|r| cols.clone().map(move |c| (r, c, String::new()))));
    true
}

fn menu(ui: &mut Ui, doc: &mut Document, st: &mut TableState, actions: &mut Vec<Action>) {
    let (rows, cols) = st.selection();
    let nr = rows.end - rows.start;
    let nc = cols.len();
    let plural = |n: u64, one: &str, many: &str| if n == 1 { one.to_owned() } else { format!("{n} {many}") };
    if ui.button(format!("{} zeichnen", plural(nc as u64, "Spalte", "Spalten"))).clicked() {
        actions.push(Action::PlotY(cols.clone()));
    }
    if nc > 1 && ui.button("Als Heatmap zeigen").clicked() {
        actions.push(Action::Heatmap(rows.clone(), cols.clone()));
    }
    if nc == 1 && ui.button("Als X-Achse verwenden").clicked() {
        actions.push(Action::PlotX(doc.view.col_src(cols.start)));
    }
    ui.separator();
    if ui.button("Kopieren").clicked() {
        match st.selected_text(doc) {
            Some(t) => ui.ctx().copy_text(t),
            None => actions.push(Action::Message("Auswahl ist zu groß für die Zwischenablage. Nutze „Exportieren“.".into())),
        }
    }
    ui.add_enabled_ui(doc.ready(), |ui| {
        if nr > 1 && ui.add(egui::Button::new("Nach unten ausfüllen").shortcut_text("Strg+D")).clicked() {
            if let Err(m) = doc.fill_down(rows.clone(), cols.clone()) {
                actions.push(Action::Error(m));
            }
        }
        let last = doc.view.n_rows();
        if rows.end < last && ui.button("Bis zur letzten Zeile ausfüllen").clicked() {
            fill(doc, st, last, actions);
        }
        ui.separator();
        if ui.button("Leere Zeile darüber einfügen").clicked() {
            doc.insert_rows(rows.start, 1);
        }
        if ui.button("Leere Zeile darunter einfügen").clicked() {
            doc.insert_rows(rows.end, 1);
        }
        if nr < doc.view.n_rows() && ui.button(format!("{} löschen", plural(nr, "Zeile", "Zeilen"))).clicked() {
            doc.delete_rows(rows.start, nr);
            st.go_to((rows.start.min(doc.view.n_rows().saturating_sub(1)), cols.start));
        }
        ui.separator();
        if ui.button("Leere Spalte links einfügen").clicked() {
            doc.put_column(cols.start, false, "Neu", "", None);
        }
        if ui.button("Leere Spalte rechts einfügen").clicked() {
            doc.put_column(cols.end, false, "Neu", "", None);
        }
        if nc < doc.view.n_cols() && ui.button(format!("{} löschen", plural(nc as u64, "Spalte", "Spalten"))).clicked() {
            doc.delete_cols(cols.clone());
            st.go_to((st.cursor.0, cols.start.min(doc.view.n_cols().saturating_sub(1))));
        }
        ui.separator();
        if ui.button("Berechnete Spalte …").clicked() {
            actions.push(Action::Formula(cols.start));
        }
        if nc == 1 && ui.button("Spalte filtern …").clicked() {
            actions.push(Action::Filter(cols.start));
        }
        if ui.button("Einheit festlegen …").clicked() {
            actions.push(Action::Units(cols.clone()));
        }
        let col = |c: usize| doc.view.col_src(c);
        let set = cols.clone().map(col).find_map(|c| doc.view.types.get(&c).map(|t| t.kind));
        ui.menu_button("Spaltentyp", |ui| {
            let mut pick = None;
            if ui.radio(set.is_none(), "Automatisch erkennen").clicked() {
                pick = Some(None);
            }
            for (k, name) in Kind::ALL {
                if ui.radio(set == Some(k), name).clicked() {
                    pick = Some(Some(k));
                }
            }
            if nc == 1 {
                ui.separator();
                if ui.button("Eigenes Zeitformat …").clicked() {
                    actions.push(Action::Import(Some(cols.start)));
                }
            }
            if let Some(k) = pick {
                let list: Vec<_> = cols.clone().map(|c| (doc.view.col_src(c), k.map(Into::into))).collect();
                doc.set_types(list);
                ui.close();
            }
        })
        .response
        .on_hover_text("Legt fest, wie Diagramme die Werte lesen, z. B. 20261231 als Datum oder 080509 als Uhrzeit. Die Datei bleibt unverändert.");
        ui.menu_button("Zeile festlegen als", |ui| {
            let r = rows.start;
            let mut f = doc.view.fmt.clone();
            let set = if ui.button("Kopfzeile (Spaltennamen)").clicked() {
                f.header_row = Some(r);
                f.unit_row = f.unit_row.filter(|&u| u > r);
                f.data_start = f.data_start.max(r + 1);
                true
            } else if ui.button("Einheitenzeile").clicked() {
                f.unit_row = Some(r);
                f.data_start = f.data_start.max(r + 1);
                true
            } else if ui.button("Erste Datenzeile").clicked() {
                f.data_start = r;
                f.header_row = f.header_row.filter(|&h| h < r);
                f.unit_row = f.unit_row.filter(|&u| u < r);
                true
            } else {
                false
            };
            if set {
                doc.set_format(f);
                actions.push(Action::Reparsed);
            }
            ui.separator();
            if ui.button("Einlesemenü …").clicked() {
                actions.push(Action::Import(None));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::split_clipboard;

    #[test]
    fn zwischenablage() {
        assert_eq!(split_clipboard("a\tb\r\nc\td\r\n"), [["a", "b"], ["c", "d"]]);
        assert_eq!(split_clipboard("\"x\ny\"\t\"1\"\"\""), [["x\ny", "1\""]]);
        assert_eq!(split_clipboard("5\""), [["5\""]]);
        assert_eq!(split_clipboard("x"), [["x"]]);
    }
}
