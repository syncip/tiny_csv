//! Gestaltung und gemeinsame Bausteine.
//!
//! Vorbild sind technische Programme wie Excel und MATLAB: ein beschriftetes Menüband oben und
//! Eigenschaftentabellen an der Seite. Alle Zeilen sind gleich hoch, alle Felder beginnen an derselben Kante.

use super::icons::{self, Icon};
use eframe::egui::{
    self, Align, Align2, Color32, Context, CornerRadius, FontFamily, FontId, Frame, Layout, Margin, Rect, Response, RichText, Sense, Stroke,
    StrokeKind, TextWrapMode, Theme, Ui, UiBuilder, pos2, vec2,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Höhe jeder Bedienzeile
pub const ROW: f32 = 24.0;
/// Breite der Beschriftung in Seitenleisten
pub const LABEL: f32 = 92.0;
/// Innenabstand der Seitenleisten
pub const PAD: f32 = 10.0;
pub const RIBBON: f32 = 88.0;
/// Höhe der Befehle in einer Gruppe: drei kleine Zeilen
const TOOLS: f32 = 66.0;

static BOLD: AtomicBool = AtomicBool::new(false);

/// Halbfette Schrift für Überschriften; ohne Windows-Schriften die normale.
pub fn bold(size: f32) -> FontId {
    if BOLD.load(Relaxed) { FontId::new(size, FontFamily::Name("fett".into())) } else { FontId::proportional(size) }
}

/// Windows-Schriften: vertrautes Bild und vollständige Symbole. Fehlen sie, gilt die eingebaute Schrift.
fn fonts(ctx: &Context) {
    let dir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
    let mut f = egui::FontDefinitions::default();
    let fat = FontFamily::Name("fett".into());
    for (file, family, first) in [
        ("segoeui.ttf", FontFamily::Proportional, true),
        ("consola.ttf", FontFamily::Monospace, true),
        ("seguisb.ttf", fat.clone(), true),
        ("seguisym.ttf", FontFamily::Proportional, false),
        ("seguisym.ttf", FontFamily::Monospace, false),
    ] {
        let Ok(bytes) = std::fs::read(dir.join(file)) else { continue };
        let mut data = egui::FontData::from_owned(bytes);
        if file.starts_with("segoeui") || file.starts_with("seguisb") {
            // Segoe UI sitzt tief in der Zeile; so stehen Schrift, Kästchen und Symbole auf einer Höhe.
            data.tweak.y_offset_factor = -0.06;
        }
        f.font_data.insert(file.to_owned(), Arc::new(data));
        let list = f.families.entry(family).or_default();
        list.insert(if first { 0 } else { list.len().min(1) }, file.to_owned());
    }
    if f.font_data.contains_key("seguisb.ttf") {
        let rest = f.families[&FontFamily::Proportional].clone();
        f.families.get_mut(&fat).unwrap().extend(rest);
        BOLD.store(true, Relaxed);
    }
    ctx.set_fonts(f);
}

/// Farben, die egui nicht selbst kennt
#[derive(Clone, Copy)]
pub struct Colors {
    /// Rahmen des Programms: Reiter, Statuszeile
    pub chrome: Color32,
    /// Menüband und Seitenleisten
    pub surface: Color32,
    /// Abschnittsköpfe, Tabellenkopf
    pub band: Color32,
    pub line: Color32,
    pub accent: Color32,
    /// Gewählter Befehl oder Eintrag
    pub pick: Color32,
    pub hover: Color32,
}

const fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

pub fn colors(dark: bool) -> Colors {
    if dark {
        Colors {
            chrome: rgb(0x1d1f21),
            surface: rgb(0x27292c),
            band: rgb(0x313438),
            line: rgb(0x43474c),
            accent: rgb(0x5aa9f0),
            pick: rgb(0x274c70),
            hover: rgb(0x383c41),
        }
    } else {
        Colors {
            chrome: rgb(0xe9ecef),
            surface: rgb(0xfcfcfd),
            band: rgb(0xeff1f4),
            line: rgb(0xd0d4d9),
            accent: rgb(0x1a66b3),
            pick: rgb(0xcfe2f6),
            hover: rgb(0xe6eef7),
        }
    }
}

pub fn of(ui: &Ui) -> Colors {
    colors(ui.visuals().dark_mode)
}

pub fn style(ctx: &Context) {
    fonts(ctx);
    ctx.set_theme(egui::ThemePreference::System);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = vec2(6.0, 4.0);
        s.spacing.button_padding = vec2(8.0, 2.0);
        s.spacing.interact_size = vec2(40.0, ROW - 2.0);
        s.spacing.icon_width = 15.0;
        s.spacing.icon_width_inner = 9.0;
        s.spacing.icon_spacing = 6.0;
        s.spacing.menu_margin = Margin::same(4);
        s.interaction.tooltip_delay = 0.3;
    });
    for (theme, dark) in [(Theme::Light, false), (Theme::Dark, true)] {
        let c = colors(dark);
        let (ink, field, button, edge) = if dark {
            (rgb(0xd8dade), rgb(0x1b1d1f), rgb(0x2f3236), rgb(0x565b61))
        } else {
            (rgb(0x23272b), Color32::WHITE, Color32::WHITE, rgb(0xb5bbc2))
        };
        ctx.style_mut_of(theme, |s| {
            let v = &mut s.visuals;
            v.panel_fill = c.surface;
            v.window_fill = c.surface;
            v.window_stroke = Stroke::new(1.0, edge);
            v.window_corner_radius = CornerRadius::same(4);
            v.menu_corner_radius = CornerRadius::same(3);
            v.extreme_bg_color = field;
            v.faint_bg_color = c.band;
            v.selection.bg_fill = c.pick;
            // Auch der Rahmen eines Eingabefelds, solange man darin schreibt: kräftig, damit man es sieht.
            v.selection.stroke = Stroke::new(2.0, if dark { rgb(0x7fb8ff) } else { rgb(0x0b62c4) });
            // Ein Cursor, der nicht blinkt, ist immer zu sehen.
            v.text_cursor.stroke = Stroke::new(2.0, if dark { Color32::WHITE } else { rgb(0x0b3a70) });
            v.text_cursor.blink = false;
            v.hyperlink_color = c.accent;
            v.button_frame = true;
            let w = &mut v.widgets;
            w.noninteractive.bg_stroke = Stroke::new(1.0, c.line);
            w.noninteractive.fg_stroke = Stroke::new(1.0, ink);
            for (x, fill, line) in [
                (&mut w.inactive, button, edge),
                (&mut w.hovered, c.hover, c.accent),
                (&mut w.active, c.pick, c.accent),
                (&mut w.open, c.hover, c.accent),
            ] {
                (x.bg_fill, x.weak_bg_fill) = (fill, fill);
                x.bg_stroke = Stroke::new(1.0, line);
                x.fg_stroke = Stroke::new(1.0, ink);
                x.expansion = 0.0;
                x.corner_radius = CornerRadius::same(2);
            }
        });
    }
}

// ---- Menüband -------------------------------------------------------------------------

/// Gruppe im Menüband: Befehle oben, Name darunter, Trennstrich rechts.
pub fn group<R>(ui: &mut Ui, caption: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let c = of(ui);
    let top = ui.cursor().min;
    let r = ui.allocate_ui_with_layout(vec2(0.0, TOOLS), Layout::left_to_right(Align::Min), |ui| {
        ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
        ui.style_mut().wrap_mode = Some(TextWrapMode::Extend);
        let r = add(ui);
        let g = ui.painter().layout_no_wrap(caption.to_owned(), FontId::proportional(11.0), Color32::PLACEHOLDER);
        let need = g.size().x + 8.0 - ui.min_rect().width();
        if need > 0.0 {
            ui.add_space(need);
        }
        r
    });
    let box_ = r.response.rect;
    let weak = ui.visuals().weak_text_color();
    ui.painter().text(pos2(box_.center().x, top.y + TOOLS + 9.0), Align2::CENTER_CENTER, caption, FontId::proportional(11.0), weak);
    ui.add_space(3.0);
    let x = ui.cursor().min.x;
    ui.painter().vline(x, top.y + 2.0..=top.y + RIBBON - 12.0, Stroke::new(1.0, c.line));
    ui.add_space(8.0);
    r.inner
}

/// Spalte aus bis zu drei kleinen Zeilen.
pub fn column<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.allocate_ui_with_layout(vec2(0.0, TOOLS), Layout::top_down(Align::Min), |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui)
    })
    .inner
}

fn face(ui: &Ui, rect: Rect, r: &Response, on: bool) {
    let c = of(ui);
    if !ui.is_enabled() {
        return;
    }
    let p = ui.painter();
    if on {
        p.rect(rect, 2.0, c.pick, Stroke::new(1.0, c.accent), StrokeKind::Inside);
    } else if r.hovered() || r.has_focus() {
        p.rect(rect, 2.0, c.hover, Stroke::new(1.0, c.line), StrokeKind::Inside);
    }
}

fn inks(ui: &Ui) -> (Color32, Color32) {
    (ui.visuals().text_color(), of(ui).accent)
}

/// Großer Befehl: Symbol über der Beschriftung, die zwei Zeilen haben darf.
pub fn big(ui: &mut Ui, icon: Icon, text: &str, on: bool) -> Response {
    let font = FontId::proportional(12.0);
    let (ink, accent) = inks(ui);
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, ink, f32::INFINITY);
    job.halign = Align::Center;
    let g = ui.painter().layout_job(job);
    let (rect, r) = ui.allocate_exact_size(vec2((g.size().x + 10.0).max(52.0), TOOLS), Sense::click());
    face(ui, rect, &r, on);
    icons::paint(ui.painter(), Rect::from_center_size(pos2(rect.center().x, rect.min.y + 17.0), vec2(26.0, 26.0)), icon, ink, accent);
    ui.painter().galley(pos2(rect.center().x, rect.min.y + 32.0), g, ink);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, text.replace('\n', " ")));
    r
}

/// Kleiner Befehl: Symbol neben der Beschriftung.
pub fn small(ui: &mut Ui, icon: Icon, text: &str, on: bool) -> Response {
    let (ink, accent) = inks(ui);
    let g = ui.painter().layout_no_wrap(text.to_owned(), FontId::proportional(12.5), ink);
    let (rect, r) = ui.allocate_exact_size(vec2(g.size().x + 32.0, TOOLS / 3.0), Sense::click());
    face(ui, rect, &r, on);
    icons::paint(ui.painter(), Rect::from_center_size(pos2(rect.min.x + 13.0, rect.center().y), vec2(16.0, 16.0)), icon, ink, accent);
    ui.painter().galley(pos2(rect.min.x + 26.0, rect.center().y - g.size().y / 2.0), g, ink);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, text));
    r
}

/// Menü unter einem Befehl des Menübands
pub fn menu<R>(button: &Response, add: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    egui::Popup::menu(button)
        .show(|ui| {
            ui.set_min_width(170.0);
            add(ui)
        })
        .map(|r| r.inner)
}

/// Einstellungen unter einem Befehl des Menübands; bleibt offen, bis daneben geklickt wird.
/// `key` öffnet das Feld für automatische Bildschirmfotos.
pub fn panel(button: &Response, key: &str, add: impl FnOnce(&mut Ui)) {
    if button.ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::unique(key))).is_some() {
        egui::Popup::open_id(&button.ctx, egui::Popup::default_response_id(button));
    }
    egui::Popup::menu(button).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        // Menüs zeichnen Haken und Schaltflächen ohne Rahmen; hier sind es Einstellungen.
        ui.reset_style();
        add(ui);
    });
}

/// Schaltfläche, die nur aus einem Symbol besteht
pub fn icon(ui: &mut Ui, icon: Icon, on: bool) -> Response {
    let (ink, accent) = inks(ui);
    let (rect, r) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
    face(ui, rect, &r, on);
    icons::paint(ui.painter(), Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), icon, ink, accent);
    r
}

// ---- Seitenleisten ---------------------------------------------------------------------

/// Rahmen einer Seitenleiste: Abschnittsköpfe reichen bis an den Rand.
pub fn side_frame(ui: &Ui) -> Frame {
    Frame::new().fill(of(ui).surface)
}

/// Aufklappbarer Abschnitt mit durchgehendem Kopf
pub fn section<R>(ui: &mut Ui, id: &str, title: impl Into<String>, open: bool, add: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    let c = of(ui);
    let id = ui.make_persistent_id(id);
    let mut st = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, open);
    let gap = std::mem::replace(&mut ui.spacing_mut().item_spacing.y, 0.0);
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), ROW + 2.0), Sense::click());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, if r.hovered() { c.hover } else { c.band });
    for y in [rect.min.y, rect.max.y] {
        p.hline(rect.x_range(), y, Stroke::new(1.0, c.line));
    }
    let (m, ink) = (pos2(rect.min.x + PAD + 4.0, rect.center().y), ui.visuals().text_color());
    let arrow = if st.is_open() { [vec2(-4.0, -2.0), vec2(0.0, 2.5), vec2(4.0, -2.0)] } else { [vec2(-2.0, -4.0), vec2(2.5, 0.0), vec2(-2.0, 4.0)] };
    p.line(arrow.map(|d| m + d).to_vec(), Stroke::new(1.5, ink));
    p.text(pos2(rect.min.x + PAD + 16.0, rect.center().y), Align2::LEFT_CENTER, title.into(), bold(13.0), ink);
    if r.clicked() {
        st.toggle(ui);
    }
    let out = st.show_body_unindented(ui, |ui| {
        ui.spacing_mut().item_spacing.y = gap;
        Frame::new()
            .inner_margin(Margin { left: PAD as i8, right: PAD as i8, top: 6, bottom: 8 })
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                add(ui)
            })
            .inner
    });
    ui.spacing_mut().item_spacing.y = gap;
    out.map(|r| r.inner)
}

/// Eine Zeile fester Höhe; der Inhalt ist senkrecht zentriert.
pub fn row<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), ROW - 2.0));
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)));
    add(&mut child)
}

/// Zeile einer Eigenschaftentabelle: Beschriftung fester Breite, rechts das Feld.
pub fn prop_w<R>(ui: &mut Ui, width: f32, label: &str, hint: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    row(ui, |ui| {
        let (rect, r) = ui.allocate_exact_size(vec2(width, ROW - 2.0), Sense::hover());
        let ink = ui.visuals().text_color();
        let color = if ui.is_enabled() { ink } else { ink.gamma_multiply(0.5) };
        let shown = clip(ui, label, width, FontId::proportional(13.0), false);
        ui.painter().text(pos2(rect.min.x, rect.center().y), Align2::LEFT_CENTER, shown, FontId::proportional(13.0), color);
        if !hint.is_empty() {
            r.on_hover_text(hint);
        }
        add(ui)
    })
}

pub fn prop<R>(ui: &mut Ui, label: &str, hint: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    prop_w(ui, LABEL, label, hint, add)
}

/// Feld, das die Zeile bis zum rechten Rand füllt
pub fn wide(ui: &mut Ui, w: impl egui::Widget) -> Response {
    let size = vec2(ui.available_width(), ROW - 2.0);
    ui.add_sized(size, w)
}

/// Zwei gleich breite Felder mit „bis“ dazwischen
pub fn span(ui: &mut Ui, mut add: impl FnMut(&mut Ui, usize) -> Response) -> bool {
    let w = ((ui.available_width() - 32.0) / 2.0).max(20.0);
    let cell = |ui: &mut Ui, k: usize, add: &mut dyn FnMut(&mut Ui, usize) -> Response| {
        let (_, rect) = ui.allocate_space(vec2(w, ROW - 2.0));
        let mut c = ui.new_child(UiBuilder::new().max_rect(rect).layout(Layout::centered_and_justified(egui::Direction::LeftToRight)));
        add(&mut c, k).changed()
    };
    let a = cell(ui, 0, &mut add);
    let (rect, _) = ui.allocate_exact_size(vec2(20.0, ROW - 2.0), Sense::hover());
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, "bis", FontId::proportional(12.5), ui.visuals().weak_text_color());
    cell(ui, 1, &mut add) | a
}

/// Auswahl aus wenigen Möglichkeiten: gleich breite, zusammenhängende Felder
pub fn choice<T: PartialEq + Copy>(ui: &mut Ui, v: &mut T, items: &[(T, &str, &str)]) -> bool {
    let c = of(ui);
    let edge = ui.visuals().widgets.inactive.bg_stroke;
    let before = *v;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW - 2.0), Sense::hover());
    let w = rect.width() / items.len() as f32;
    for (i, (x, name, hint)) in items.iter().enumerate() {
        let cell = Rect::from_min_size(rect.min + vec2(w * i as f32, 0.0), vec2(w, rect.height()));
        let r = ui.interact(cell, ui.scope_id().with((rect.min.x as i32, rect.min.y as i32, i)), Sense::click());
        let r = if hint.is_empty() { r } else { r.on_hover_text(*hint) };
        if r.clicked() {
            *v = *x;
        }
        let on = *v == *x;
        let fill = if on {
            c.pick
        } else if r.hovered() {
            c.hover
        } else {
            ui.visuals().extreme_bg_color
        };
        ui.painter().rect_filled(cell, 0.0, fill);
        let ink = if on { picked_ink(ui) } else { ui.visuals().text_color() };
        let font = FontId::proportional(12.5);
        let text = clip(ui, name, w - 4.0, font.clone(), false);
        ui.painter().text(cell.center(), Align2::CENTER_CENTER, text, font, ink);
        if i > 0 {
            ui.painter().vline(cell.min.x, cell.y_range(), edge);
        }
    }
    ui.painter().rect_stroke(rect, 2.0, edge, StrokeKind::Inside);
    *v != before
}

/// Ankreuzfeld in einer Zeile mit anderem. Jedes Feld erklärt beim Überfahren, was es bewirkt.
pub fn check(ui: &mut Ui, on: &mut bool, text: &str, hint: &str) -> Response {
    ui.checkbox(on, text).on_hover_text(hint).on_disabled_hover_text(hint)
}

/// Ankreuzfeld über die ganze Zeile. Lange Namen behalten ihr Ende, denn dort unterscheiden sie sich.
pub fn check_row(ui: &mut Ui, on: &mut bool, text: &str, hint: &str) -> Response {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), ROW - 2.0));
    let font = FontId::proportional(13.0);
    let shown = clip(ui, text, rect.width() - 24.0, font, true);
    let cut = shown != text;
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)));
    let r = child.checkbox(on, shown);
    let hint = if cut { format!("{text}\n\n{hint}") } else { hint.to_owned() };
    r.on_hover_text(&hint).on_disabled_hover_text(hint)
}

/// Eintrag einer Liste; rechts bleibt `reserve` für Schaltflächen frei.
pub fn entry(ui: &mut Ui, text: &str, on: bool, reserve: f32) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2((ui.available_width() - reserve).max(20.0), ROW - 2.0), Sense::click());
    let c = of(ui);
    if on {
        ui.painter().rect_filled(rect, 2.0, c.pick);
    } else if r.hovered() {
        ui.painter().rect_filled(rect, 2.0, c.hover);
    }
    let font = FontId::proportional(13.0);
    let shown = clip(ui, text, rect.width() - 12.0, font.clone(), true);
    let ink = if on { picked_ink(ui) } else { ui.visuals().text_color() };
    ui.painter().text(pos2(rect.min.x + 6.0, rect.center().y), Align2::LEFT_CENTER, &shown, font, ink);
    if shown != text { r.on_hover_text(text) } else { r }
}

/// Auswahlliste, die den Rest der Zeile füllt
pub fn combo(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, text: impl Into<String>, add: impl FnOnce(&mut Ui)) {
    combo_with(ui, id, text, egui::PopupCloseBehavior::CloseOnClick, 220.0, add);
}

/// Auswahlliste mit Feldern darin: Sie bleibt offen, bis daneben geklickt wird oder der Inhalt sie schließt.
pub fn combo_open(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, text: impl Into<String>, add: impl FnOnce(&mut Ui)) {
    combo_with(ui, id, text, egui::PopupCloseBehavior::CloseOnClickOutside, 480.0, add);
}

fn combo_with(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    text: impl Into<String>,
    close: egui::PopupCloseBehavior,
    height: f32,
    add: impl FnOnce(&mut Ui),
) {
    let w = ui.available_width();
    let arrow = |ui: &Ui, r: Rect, v: &egui::style::WidgetVisuals, _: bool| {
        let c = r.center();
        ui.painter().line([vec2(-4.0, -2.0), vec2(0.0, 2.5), vec2(4.0, -2.0)].map(|d| c + d).to_vec(), Stroke::new(1.5, v.fg_stroke.color));
    };
    egui::ComboBox::from_id_salt(id).icon(arrow).width(w).height(height).close_behavior(close).truncate().selected_text(text.into()).show_ui(ui, |ui| {
        ui.style_mut().wrap_mode = Some(TextWrapMode::Extend);
        add(ui);
    });
}

/// Gleich breite Schaltflächen nebeneinander; liefert die angeklickte.
pub fn buttons(ui: &mut Ui, items: &[(&str, &str, bool)]) -> Option<usize> {
    let gap = ui.spacing().item_spacing.x;
    let w = (ui.available_width() - gap * (items.len() - 1) as f32) / items.len() as f32;
    let mut hit = None;
    row(ui, |ui| {
        for (i, (text, hint, on)) in items.iter().enumerate() {
            let b = egui::Button::new(RichText::new(*text).size(12.5)).min_size(vec2(w, ROW - 2.0)).truncate();
            let r = ui.add_enabled_ui(*on, |ui| ui.add_sized(vec2(w, ROW - 2.0), b)).inner;
            let r = if hint.is_empty() { r } else { r.on_hover_text(*hint).on_disabled_hover_text(*hint) };
            if r.clicked() {
                hit = Some(i);
            }
        }
    });
    hit
}

pub enum CardAct {
    Remove,
    Up,
}

/// Umrandeter Schritt einer Kette mit Titel, „früher“ und „entfernen“
pub fn card(ui: &mut Ui, title: &str, can_up: bool, add: impl FnOnce(&mut Ui)) -> Option<CardAct> {
    let mut act = None;
    let line = Stroke::new(1.0, of(ui).line);
    Frame::new().stroke(line).corner_radius(3).inner_margin(Margin { left: 8, right: 4, top: 2, bottom: 4 }).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        row(ui, |ui| {
            let w = ui.available_width() - 52.0;
            let (rect, _) = ui.allocate_exact_size(vec2(w, ROW - 2.0), Sense::hover());
            let ink = ui.visuals().text_color();
            let text = clip(ui, title, w, bold(13.0), false);
            ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, text, bold(13.0), ink);
            ui.spacing_mut().item_spacing.x = 2.0;
            if ui.add_enabled_ui(can_up, |ui| icon(ui, icons::UP, false)).inner.on_hover_text("Früher ausführen").clicked() {
                act = Some(CardAct::Up);
            }
            if icon(ui, icons::CLOSE, false).on_hover_text("Entfernen").clicked() {
                act = Some(CardAct::Remove);
            }
        });
        Frame::new().inner_margin(Margin { right: 4, ..Margin::ZERO }).show(ui, add);
    });
    act
}

/// Zeile einer Wertetabelle: Name links, Zahl rechtsbündig
pub fn value(ui: &mut Ui, label: &str, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW - 4.0), Sense::hover());
    let (p, v) = (ui.painter(), ui.visuals());
    p.text(rect.left_center(), Align2::LEFT_CENTER, label, FontId::proportional(13.0), v.text_color());
    p.text(rect.right_center(), Align2::RIGHT_CENTER, text, FontId::proportional(13.0), v.text_color());
    p.hline(rect.x_range(), rect.max.y + 2.0, Stroke::new(1.0, of(ui).line.gamma_multiply(0.6)));
}

pub fn warn(ui: &mut Ui, text: impl Into<String>) {
    let c = ui.visuals().warn_fg_color;
    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(c)).wrap());
}

pub fn error(ui: &mut Ui, text: impl Into<String>) {
    let c = ui.visuals().error_fg_color;
    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(c)).wrap());
}

/// Reiter einer Leiste: der aktive geht in die Fläche darunter über.
pub fn tab(ui: &mut Ui, text: &str, on: bool, height: f32, close: bool) -> (Response, bool) {
    let c = of(ui);
    let font = if on { bold(13.0) } else { FontId::proportional(13.0) };
    let shown = clip(ui, text, 240.0, font.clone(), true);
    let g = ui.painter().layout_no_wrap(shown, font, ui.visuals().text_color());
    let extra = if close { 22.0 } else { 0.0 };
    let (rect, r) = ui.allocate_exact_size(vec2(g.size().x + 28.0 + extra, height), Sense::click());
    let p = ui.painter();
    if on {
        p.rect_filled(rect, 0.0, c.surface);
        p.rect_filled(Rect::from_min_size(rect.min, vec2(rect.width(), 2.0)), 0.0, c.accent);
    } else if r.hovered() {
        p.rect_filled(rect, 0.0, c.hover);
    }
    p.vline(rect.max.x - 0.5, rect.y_range(), Stroke::new(1.0, c.line));
    p.galley(pos2(rect.min.x + 14.0, rect.center().y - g.size().y / 2.0), g, ui.visuals().text_color());
    let mut shut = false;
    if close {
        let x = Rect::from_center_size(pos2(rect.max.x - 15.0, rect.center().y), vec2(18.0, 18.0));
        let b = ui.interact(x, r.id.with("zu"), Sense::click()).on_hover_text("Schließen (Strg+W)");
        if b.hovered() {
            ui.painter().rect_filled(x, 2.0, c.line);
        }
        icons::paint(ui.painter(), x.shrink(2.0), icons::CLOSE, ui.visuals().weak_text_color(), c.accent);
        shut = b.clicked();
    }
    (r, shut)
}

/// Feld der Statuszeile mit Trennstrich rechts
pub fn cell(ui: &mut Ui, text: &str, click: bool) -> Response {
    let weak = ui.visuals().text_color();
    let g = ui.painter().layout_no_wrap(text.to_owned(), FontId::proportional(12.0), weak);
    let sense = if click { Sense::click() } else { Sense::hover() };
    let (rect, r) = ui.allocate_exact_size(vec2(g.size().x + 20.0, ui.max_rect().height()), sense);
    let c = of(ui);
    if click && r.hovered() {
        ui.painter().rect_filled(rect, 0.0, c.hover);
    }
    ui.painter().galley(pos2(rect.min.x + 10.0, rect.center().y - g.size().y / 2.0), g, weak);
    ui.painter().vline(rect.max.x, rect.y_range().shrink(5.0), Stroke::new(1.0, c.line));
    r
}

pub fn swatch(ui: &mut Ui, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(14.0, ROW - 2.0), Sense::hover());
    ui.painter().rect_filled(Rect::from_center_size(r.center(), vec2(12.0, 12.0)), 2.0, color);
}

/// Erklärender Satz in einer Seitenleiste
pub fn note(ui: &mut Ui, text: impl Into<String>) {
    ui.add(egui::Label::new(RichText::new(text).size(12.0).weak()).wrap());
}

/// Kürzt einen Text auf `width`; mit `tail` bleibt das Ende stehen.
pub fn clip(ui: &Ui, text: &str, width: f32, font: FontId, tail: bool) -> String {
    let fits = |t: &str| ui.painter().layout_no_wrap(t.to_owned(), font.clone(), Color32::PLACEHOLDER).size().x <= width;
    if fits(text) {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let cut = |n: usize| -> String {
        if tail {
            std::iter::once('…').chain(chars[chars.len() - n..].iter().copied()).collect()
        } else {
            chars[..n].iter().copied().chain(['…']).collect()
        }
    };
    let (mut lo, mut hi) = (0, chars.len());
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if fits(&cut(mid)) { lo = mid } else { hi = mid }
    }
    cut(lo)
}

// ---- Fenster ---------------------------------------------------------------------------

/// Fenster mit `width` als erster Breite. Die Ränder lassen sich ziehen, die Höhe folgt dem Inhalt.
pub fn window<'a>(ctx: &egui::Context, title: &'a str, width: f32) -> egui::Window<'a> {
    window_at(ctx, title, width, ctx.content_rect().center())
}

/// Wie [`window`], beim ersten Öffnen mit der Mitte an `mid`
pub fn window_at<'a>(ctx: &egui::Context, title: &'a str, width: f32, mid: egui::Pos2) -> egui::Window<'a> {
    // Größen bleiben über Neustarts erhalten. Die 3 verwirft einmalig jene, die bis 0.6.0 von selbst gewachsen waren.
    let id = egui::Id::unique(("fenster", 3, title));
    let width = width.min(ctx.content_rect().width() - 24.0);
    let w = egui::Window::new(RichText::new(title).font(bold(14.0)))
        .id(id)
        .collapsible(false)
        .resizable([true, false])
        .default_size(vec2(width, 0.0))
        .min_width(width.min(360.0))
        .default_pos(mid - vec2(width / 2.0, 200.0));
    // Ein Ankerpunkt in der Mitte ließe das Fenster beim Ziehen am Rand zittern. Deshalb wird es
    // beim Öffnen mittig gesetzt, bis seine Größe feststeht.
    let Some(size) = ctx.memory(|m| m.area_rect(id)).map(|r| r.size()).filter(|s| s.y > 0.0) else { return w };
    let (last, done) = ctx.data(|d| d.get_temp::<(egui::Vec2, bool)>(id)).unwrap_or_default();
    if done {
        return w;
    }
    ctx.data_mut(|d| d.insert_temp(id, (size, size == last)));
    w.current_pos(mid - size / 2.0)
}

/// Höhe einer Liste, die den Platz eines größer gezogenen Fensters bekommt, mindestens `least`.
/// Gehört zu [`stretched`] und in die oberste Ebene des Fensters, das in der Höhe ziehbar sein muss.
pub fn stretch(ui: &Ui, id: &str, least: f32) -> f32 {
    let below: Option<f32> = ui.data_mut(|d| d.get_persisted(egui::Id::unique(("strecken", id))));
    let room = ui.max_rect().bottom() - ui.cursor().top();
    below.map_or(least, |b| (room - b).floor().max(least))
}

/// Am Ende des Fensters: merkt sich, wie viel unter der Liste steht, deren unterer Rand `bottom` war. Es gilt das
/// Meiste, was dort je stand. Sonst nähme sich die Liste den Platz einer Zeile wie „wird gerechnet …“, sobald sie
/// verschwindet, und das Fenster wüchse bei jeder Berechnung.
pub fn stretched(ui: &Ui, id: &str, bottom: f32) {
    let below = ui.min_rect().bottom() - bottom;
    let id = egui::Id::unique(("strecken", id));
    // Wie die Fenstergröße über Neustarts hinweg
    ui.data_mut(|d| {
        let most = d.get_persisted::<f32>(id).map_or(below, |b| b.max(below));
        d.insert_persisted(id, most);
    });
}

/// Breite eines einzeiligen Texts in Grundschrift
pub fn text_width(ctx: &egui::Context, text: &str) -> f32 {
    ctx.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), FontId::proportional(13.0), Color32::PLACEHOLDER).size().x)
}

/// Fußzeile eines Fensters mit „Abbrechen“ und der Bestätigung. `Some(true)`: bestätigt, `Some(false)`: abgebrochen
pub fn footer(ui: &mut Ui, ok: &str, enabled: bool) -> Option<bool> {
    ui.add_space(4.0);
    ui.separator();
    let mut hit = None;
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 28.0), Layout::right_to_left(Align::Center), |ui| hit = confirm(ui, ok, enabled));
    hit
}

/// Bestätigung und links daneben „Abbrechen“, in einer Zeile von rechts nach links
pub fn confirm(ui: &mut Ui, ok: &str, enabled: bool) -> Option<bool> {
    let go = primary(ui, ok, enabled);
    let no = ui.add(egui::Button::new("Abbrechen").min_size(vec2(96.0, 26.0)));
    let no = no.on_hover_text("Schließt das Fenster und verwirft die Änderungen darin").clicked();
    if go { Some(true) } else { no.then_some(false) }
}

/// Hervorgehobene Schaltfläche
pub fn primary(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let fill = if ui.visuals().dark_mode { rgb(0x1f6fb8) } else { of(ui).accent };
    let b = egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(fill).min_size(vec2(96.0, 26.0));
    ui.add_enabled(enabled, b).clicked()
}

/// Eine laufende Berechnung, wie sie über der Ansicht angezeigt wird
pub struct Busy {
    pub title: String,
    pub detail: String,
    /// Anteil von 0 bis 1, falls bekannt
    pub part: Option<f32>,
    pub started: std::time::Instant,
}

impl Busy {
    pub fn of<T>(job: &crate::core::job::Job<T>, title: impl Into<String>) -> Self {
        use std::sync::atomic::Ordering::Relaxed;
        let part = (job.progress.total.load(Relaxed) > 0).then(|| job.progress.fraction());
        Self { title: title.into(), detail: String::new(), part, started: job.started }
    }

    /// Geschätzte Restzeit, sobald sie sich sinnvoll schätzen lässt
    pub fn left(&self) -> Option<String> {
        let (p, t) = (self.part.filter(|p| *p > 0.03)?, self.started.elapsed().as_secs_f32());
        let s = t / p * (1.0 - p);
        match s {
            _ if t < 0.7 || s < 0.5 => None,
            s if s < 90.0 => Some(format!("noch etwa {} s", s.ceil())),
            s => Some(format!("noch etwa {} min", (s / 60.0).ceil())),
        }
    }

    /// Einzelheiten und Restzeit in einer Zeile
    pub fn text(&self) -> String {
        [Some(self.detail.clone()).filter(|d| !d.is_empty()), self.left()].into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }
}

/// Fortschrittsbalken; ohne bekannten Anteil wandert ein Stück hin und her.
pub fn gauge(ui: &Ui, rect: Rect, part: Option<f32>) {
    let c = of(ui);
    ui.painter().rect_filled(rect, 2.0, c.line);
    let (a, b) = match part {
        Some(p) => (0.0, p.clamp(0.0, 1.0)),
        None => {
            let t = (ui.input(|i| i.time) * 0.9).sin() as f32 * 0.5 + 0.5;
            (t * 0.7, t * 0.7 + 0.3)
        }
    };
    let x = |t: f32| rect.min.x + rect.width() * t;
    ui.painter().rect_filled(Rect::from_x_y_ranges(x(a)..=x(b), rect.y_range()), 2.0, c.accent);
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(40));
}

/// Meldung oben in der Ansicht: woran gerade gerechnet wird und wie weit es ist.
pub fn busy(ui: &Ui, area: Rect, b: &Busy) {
    let wait = std::time::Duration::from_millis(250);
    let t = b.started.elapsed();
    if t < wait {
        // Kurze Rechnungen sollen nicht aufblitzen.
        ui.ctx().request_repaint_after(wait - t);
        return;
    }
    let text = b.text();
    let w = 360.0f32.min(area.width() - 20.0);
    let size = vec2(w, 70.0);
    let rect = Rect::from_min_size(pos2(area.center().x - w / 2.0, area.min.y + 14.0), size);
    let (v, p) = (ui.visuals(), ui.painter());
    p.add(v.popup_shadow.as_shape(rect, 4.0));
    p.rect(rect, 4.0, of(ui).surface, Stroke::new(1.0, of(ui).accent), egui::StrokeKind::Inside);
    let top = rect.min.y + 18.0;
    egui::Spinner::new().paint_at(ui, Rect::from_center_size(pos2(rect.min.x + 20.0, top), vec2(15.0, 15.0)));
    let title = clip(ui, &b.title, w - 96.0, bold(13.0), false);
    p.text(pos2(rect.min.x + 36.0, top), Align2::LEFT_CENTER, title, bold(13.0), v.text_color());
    if let Some(f) = b.part {
        p.text(pos2(rect.max.x - 12.0, top), Align2::RIGHT_CENTER, format!("{:.0} %", (f * 100.0).floor()), bold(13.0), v.text_color());
    }
    gauge(ui, Rect::from_min_size(pos2(rect.min.x + 12.0, rect.min.y + 34.0), vec2(w - 24.0, 5.0)), b.part);
    let font = FontId::proportional(12.0);
    p.text(pos2(rect.max.x - 12.0, rect.max.y - 15.0), Align2::RIGHT_CENTER, "Esc bricht ab", font.clone(), v.weak_text_color());
    if !text.is_empty() {
        let text = clip(ui, &text, w - 110.0, font.clone(), false);
        p.text(pos2(rect.min.x + 12.0, rect.max.y - 15.0), Align2::LEFT_CENTER, text, font, v.weak_text_color());
    }
}

/// Schrift auf einem gewählten Eintrag
fn picked_ink(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode { Color32::WHITE } else { rgb(0x0c3c6e) }
}
