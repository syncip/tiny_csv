//! Fenster „Dateien verknüpfen“: holt Spalten einer anderen Datei auf die Zeit dieser Datei.

use super::chart::{Chart, grid_color};
use super::surface::num as short;
use super::{axis_picker, colors, column_list, fmt_mark, fmt_time, kit};
use crate::core::detect::{Kind, split_unit};
use crate::core::doc::Document;
use crate::core::job::{Job, Poll};
use crate::core::view::{Axis, ColSrc, View};
use crate::sync::{self, Between, Beyond, Map, Match};
use eframe::egui::{self, Context, Ui};
use egui_plot::{Line, Plot, PlotPoints};
use std::sync::Arc;

/// Woher die Zuordnung der Zeiten kommt
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    /// Ein Signal, das beide Dateien gleichartig zeigen, gibt sie vor.
    Signals,
    /// Beide Uhren gehen gleich.
    Clock,
    /// Erster Wert auf ersten, letzter auf letzten
    Span,
    Hand,
}

/// Name, Einheit und Werte einer Spalte für die Zieldatei
pub type Column = (String, String, Vec<f64>);

type Pair = (Vec<f64>, Vec<f64>);
/// Zeit und Signal des Ziels und der Quelle. Die Zeit der Quelle beginnt bei 0; ihr erster Wert steht daneben.
type Loaded = (Pair, Pair, f64);

const LABEL: f32 = 130.0;

pub struct Link {
    pub target: u64,
    pub source: u64,
    /// Zeit beider Dateien; bei der Quelle heißt `Row`, dass es keine gibt.
    time: [Axis; 2],
    /// Signal beider Dateien zum Vergleichen
    signal: [ColSrc; 2],
    pub mode: Mode,
    /// Die Abtastrate oder das Verhältnis der Uhren wird mitgesucht.
    pub search: bool,
    pub map: Map,
    pub between: Between,
    pub beyond: Beyond,
    /// Spalten der Quelle, die übernommen werden
    cols: Vec<ColSrc>,
    /// Diese Spalte wird danach X-Achse des Diagramms.
    show: Option<ColSrc>,
    load: Option<Job<Option<Loaded>>>,
    data: Option<Arc<Loaded>>,
    loaded: String,
    find: Option<Job<Result<Map, String>>>,
    /// Wofür zuletzt zugeordnet wurde
    found: String,
    pub hit: Option<Match>,
    judged: Option<Map>,
    lines: [Vec<[f64; 2]>; 2],
    error: Option<String>,
    work: Option<Job<Result<Vec<Column>, String>>>,
    rev: u64,
    /// Übernimmt ohne Klick, für Bildschirmfotos.
    pub confirm: bool,
}

pub enum Done {
    Close,
    /// Neue Spalten; dazu welche davon X-Achse wird und welches Signal des Ziels darüber erscheint
    Columns(Vec<Column>, Option<(usize, ColSrc)>, String),
}

/// Sekunden je Einheit einer Zeitachse, falls bekannt
fn seconds(v: &View, a: Axis) -> Option<f64> {
    let Axis::Col(c) = a else { return matches!(a, Axis::Pair(..)).then_some(1.0) };
    let c = v.col_pos(c)?;
    if v.kind(c).is_time() {
        return Some(1.0);
    }
    Some(match title(v, c).1.to_lowercase().as_str() {
        "s" | "sec" | "sek" => 1.0,
        "ms" => 1e-3,
        "us" | "µs" => 1e-6,
        "ns" => 1e-9,
        "min" => 60.0,
        "h" => 3600.0,
        _ => return None,
    })
}

/// Name und Einheit einer Spalte, auch wenn die Einheit im Namen steht
fn title(v: &View, c: usize) -> (String, String) {
    let (n, u) = (v.col_name(c), v.col_unit(c));
    if u.is_empty() { split_unit(&n) } else { (n, u) }
}

fn label(v: &View, c: usize) -> String {
    let (n, u) = title(v, c);
    if u.is_empty() { n } else { format!("{n} [{u}]") }
}

/// Zahlenspalten außer der Zeit. Scannerdateien haben Tausende Spalten, deshalb nur die ersten.
fn numbers(v: &View, time: Axis) -> Vec<usize> {
    (0..v.n_cols().min(500)).filter(|&c| !time.cols().any(|x| x == v.col_src(c)) && v.kind(c) == Kind::Number).collect()
}

fn find<'a>(docs: &[&'a Document], id: u64) -> Option<&'a Document> {
    docs.iter().copied().find(|d| d.id == id)
}

/// Kleinster und größter lesbarer Wert
fn ends(v: &[f64]) -> (f64, f64) {
    v.iter().filter(|v| v.is_finite()).fold((f64::INFINITY, f64::NEG_INFINITY), |m, v| (m.0.min(*v), m.1.max(*v)))
}

impl Link {
    /// Schlägt Ziel und Quelle vor: Ziel ist möglichst eine Datei mit Zeitachse.
    pub fn new(docs: &[&Document], active: u64) -> Option<Self> {
        let me = find(docs, active).filter(|d| d.ready())?;
        let timed = |d: &Document| Chart::guess_x(d) != Axis::Row;
        let others = || docs.iter().copied().filter(|d| d.id != active && d.ready());
        let other = others().find(|d| timed(d) != timed(me)).or_else(|| others().next())?;
        let (a, b) = if !timed(me) && timed(other) { (other, me) } else { (me, other) };
        let mut l = Self {
            target: a.id,
            source: b.id,
            time: [Axis::Row; 2],
            signal: [ColSrc::Orig(0); 2],
            mode: Mode::Signals,
            search: true,
            map: Map { start: 0.0, step: 1.0 },
            between: Between::Linear,
            beyond: Beyond::Empty,
            cols: vec![],
            show: None,
            load: None,
            data: None,
            loaded: String::new(),
            find: None,
            found: String::new(),
            hit: None,
            judged: None,
            lines: [vec![], vec![]],
            error: None,
            work: None,
            rev: 0,
            confirm: false,
        };
        l.suggest(a, 0);
        l.suggest(b, 1);
        Some(l)
    }

    /// Vorgaben für eine neu gewählte Datei; `k` ist 0 für das Ziel und 1 für die Quelle.
    fn suggest(&mut self, d: &Document, k: usize) {
        let v = &d.view;
        self.time[k] = Chart::guess_x(d);
        let all = numbers(v, self.time[k]);
        self.signal[k] = v.col_src(all.first().copied().unwrap_or(0));
        if k == 1 {
            let list: Vec<ColSrc> = all.iter().map(|c| v.col_src(*c)).collect();
            // Aus breiten Dateien will kaum jemand alles.
            self.cols = if list.len() <= 12 { list } else { vec![self.signal[1]] };
            self.show = self.cols.iter().copied().find(|c| *c != self.signal[1]);
            // Ohne Zeit in der Quelle ist die Abtastrate unbekannt, sonst gehen die Uhren vermutlich gleich.
            self.search = self.time[1] == Axis::Row;
        }
        self.mode = Mode::Signals;
    }

    /// Zeiteinheiten des Ziels je Zeiteinheit der Quelle, wenn beide Uhren richtig gehen
    fn clocks(&self, a: &Document, b: &Document) -> f64 {
        match (seconds(&a.view, self.time[0]), seconds(&b.view, self.time[1])) {
            (Some(x), Some(t)) => t / x,
            _ => 1.0,
        }
    }

    pub fn busy(&self) -> bool {
        self.load.is_some() || self.find.is_some() || self.work.is_some()
    }

    /// Lädt, was für die Zuordnung nötig ist, und ordnet nach jeder Änderung neu zu.
    fn update(&mut self, a: &Document, b: &Document) {
        let want = format!("{} {} {} {} {:?} {:?}", a.id, a.stamp, b.id, b.stamp, self.time, self.signal);
        if want != self.loaded {
            (self.loaded, self.data, self.hit, self.judged) = (want, None, None, None);
            (self.find, self.error, self.lines) = (None, None, Default::default());
            self.found.clear();
            let (va, vb, t, s) = (a.view.clone(), b.view.clone(), self.time, self.signal);
            self.load = Some(Job::spawn("Signale laden", move |p| {
                let read = |v: &View, k: usize| {
                    let mut l = v.axis_values(&[t[k], Axis::Col(s[k])], p)?;
                    let y = l.pop()?;
                    Some((l.pop()?, y))
                };
                let (x, (mut t, y)) = (read(&va, 0)?, read(&vb, 1)?);
                let first = zero(&mut t);
                Some((x, (t, y), first))
            }));
        }
        const UNREAD: &str = "Die Signale ließen sich nicht lesen.";
        match self.load.as_ref().map(Job::poll) {
            Some(Poll::Ready(d)) => {
                self.load = None;
                self.data = d.map(Arc::new);
                self.error = self.data.is_none().then(|| UNREAD.into());
            }
            Some(Poll::Failed) => (self.load, self.error) = (None, Some(UNREAD.into())),
            _ => {}
        }
        let Some(data) = self.data.clone() else { return };
        let ((x, y), (t, z), first) = (&data.0, &data.1, data.2);
        // Nach dem Laden gilt erst einmal das Verhältnis der Uhren, danach ein eingetragener Wert.
        if self.found.is_empty() && self.time[1] != Axis::Row && self.mode != Mode::Hand {
            self.map.step = self.clocks(a, b);
        }
        let fixed = (!self.search).then_some(self.map.step);
        let want = format!("{:?} {:?}", self.mode, fixed.filter(|_| self.mode == Mode::Signals));
        if want != self.found {
            (self.found, self.error, self.find) = (want, None, None);
            match self.mode {
                Mode::Signals => {
                    let d = data.clone();
                    self.find = Some(Job::spawn("Signale vergleichen", move |p| {
                        sync::align((&d.0.0, &d.0.1), (&d.1.0, &d.1.1), fixed, p)
                    }));
                }
                Mode::Clock => {
                    let s = self.clocks(a, b);
                    self.map = Map { start: first * s, step: s };
                }
                Mode::Span => {
                    let (x, t) = (ends(x), ends(t));
                    let step = (x.1 - x.0) / (t.1 - t.0);
                    if step.is_finite() && step > 0.0 {
                        self.map = Map { start: x.0 - step * t.0, step };
                    } else {
                        self.error = Some("Eine der Dateien hat keine Messdauer.".into());
                    }
                }
                Mode::Hand => {}
            }
        }
        match self.find.as_ref().map(Job::poll) {
            Some(Poll::Ready(r)) => {
                self.find = None;
                match r {
                    Ok(m) => self.map = m,
                    Err(e) => self.error = Some(e),
                }
            }
            Some(Poll::Failed) => (self.find, self.error) = (None, Some("Der Vergleich ist fehlgeschlagen.".into())),
            _ => {}
        }
        if self.find.is_none() && self.judged != Some(self.map) {
            self.judged = Some(self.map);
            self.hit = sync::compare((x, y), (t, z), self.map);
            // Gegenläufige Signale erscheinen gespiegelt, damit sie sich decken können.
            let (f, o) = match self.hit {
                Some(h) => (h.factor, h.offset),
                None => {
                    let (p, q) = (ends(y), ends(z));
                    let f = (p.1 - p.0) / (q.1 - q.0);
                    if f.is_finite() { (f, p.0 - f * q.0) } else { (1.0, 0.0) }
                }
            };
            let m = self.map;
            self.lines = [thin(x.iter().zip(y).map(|(x, y)| [*x, *y])), thin(t.iter().zip(z).map(|(t, z)| [m.start + m.step * t, f * z + o]))];
        }
    }

    pub fn show(&mut self, ctx: &Context, docs: &[&Document]) -> Option<Done> {
        let (Some(a), Some(b)) = (find(docs, self.target), find(docs, self.source)) else { return Some(Done::Close) };
        if !a.ready() || !b.ready() {
            return None;
        }
        if self.work.is_none() {
            // Eine Spalte kann inzwischen gelöscht sein.
            for (k, d) in [(0, a), (1, b)] {
                if d.view.col_pos(self.signal[k]).is_none() || d.view.axis_info(self.time[k]).is_none() {
                    self.suggest(d, k);
                }
            }
            self.cols.retain(|c| b.view.col_pos(*c).is_some());
            self.update(a, b);
        }
        match self.work.as_ref().map(Job::poll) {
            Some(Poll::Ready(Ok(list))) => {
                self.work = None;
                if a.revision != self.rev {
                    self.error = Some("Die Zieldatei wurde währenddessen geändert. Bitte erneut übernehmen.".into());
                } else {
                    let at = self.show.and_then(|c| self.cols.iter().position(|x| *x == c));
                    return Some(Done::Columns(list, at.map(|k| (k, self.signal[0])), self.note(a, b)));
                }
            }
            Some(Poll::Ready(Err(e))) => (self.work, self.error) = (None, Some(e)),
            Some(Poll::Failed) => (self.work, self.error) = (None, Some("Das Umrechnen ist fehlgeschlagen.".into())),
            _ => {}
        }
        if self.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
        let (mut keep, mut foot) = (true, None);
        kit::window(ctx, "Dateien verknüpfen", 780.0).resizable(true).open(&mut keep).show(ctx, |ui| {
            ui.add_enabled_ui(self.work.is_none(), |ui| self.ui(ui, docs, a, b));
            let ok = !self.busy() && !self.cols.is_empty() && self.data.is_some() && self.map.step > 0.0 && self.error.is_none();
            foot = kit::footer(ui, "Übernehmen", ok);
        });
        if foot == Some(true) || std::mem::take(&mut self.confirm) && !self.busy() {
            self.start(a, b);
        }
        (!keep || foot == Some(false)).then_some(Done::Close)
    }

    /// Herkunft der neuen Spalten fürs Protokoll
    fn note(&self, a: &Document, b: &Document) -> String {
        let name = |d: &Document, c: ColSrc| d.view.col_pos(c).map_or(String::new(), |c| d.view.col_name(c));
        let how = match self.mode {
            Mode::Signals => format!("über ähnliche Signale „{}“ und „{}“", name(a, self.signal[0]), name(b, self.signal[1])),
            Mode::Clock => "über gleiche Uhrzeit".into(),
            Mode::Span => "über gleiche Dauer".into(),
            Mode::Hand => "von Hand".into(),
        };
        let between = match self.between {
            Between::Linear => "linear",
            Between::Smooth => "glatt",
            Between::Mean => "gemittelt",
            Between::Nearest => "nächster Wert",
        };
        let beyond = match self.beyond {
            Beyond::Empty => "leer",
            Beyond::Hold => "Randwert",
            Beyond::Line => "extrapoliert",
        };
        let r = self.hit.map_or(String::new(), |h| format!(", Übereinstimmung {}", percent(h.r.abs())));
        format!(
            "aus {} umgerechnet, Zeit zugeordnet {how}: Zielzeit = {} + {} · Zeit seit Beginn der Quelle{r}, Zwischenwerte {between}, außerhalb {beyond}",
            b.path.display(),
            self.map.start,
            self.map.step
        )
    }

    fn start(&mut self, a: &Document, b: &Document) {
        self.rev = a.revision;
        let (va, vb, t, cols) = (a.view.clone(), b.view.clone(), self.time, self.cols.clone());
        let (map, between, beyond) = (self.map, self.between, self.beyond);
        self.work = Some(Job::spawn("Spalten umrechnen", move |p| {
            let lost = || "Die Spalten ließen sich nicht lesen.".to_owned();
            let x = va.axis_values(&[t[0]], p).and_then(|mut v| v.pop()).ok_or_else(lost)?;
            let need: Vec<Axis> = std::iter::once(t[1]).chain(cols.iter().map(|c| Axis::Col(*c))).collect();
            let mut v = vb.axis_values(&need, p).ok_or_else(lost)?.into_iter();
            let mut t = v.next().ok_or_else(lost)?;
            zero(&mut t);
            v.zip(&cols)
                .map(|(y, c)| {
                    let (name, unit) = vb.col_pos(*c).map(|c| title(&vb, c)).unwrap_or_default();
                    Ok((name, unit, sync::resample(&x, (&t, &y), map, between, beyond)?))
                })
                .collect()
        }));
    }

    fn ui(&mut self, ui: &mut Ui, docs: &[&Document], a: &Document, b: &Document) {
        kit::note(ui, "Die gewählten Spalten der Quelle kommen als neue Spalten in die Zieldatei, umgerechnet auf deren Zeitpunkte und Abtastrate.");
        let mut swap = false;
        ui.columns(2, |c| {
            for (k, (d, name)) in [(a, "Ziel"), (b, "Quelle")].into_iter().enumerate() {
                let ui = &mut c[k];
                ui.push_id(("seite", k), |ui| swap |= self.side(ui, docs, k, d, name));
            }
        });
        swap |= kit::buttons(ui, &[("⇄  Ziel und Quelle tauschen", "Dann gelten Zeitpunkte und Abtastrate der anderen Datei.", true)]).is_some();
        if swap {
            (self.target, self.source) = (b.id, a.id);
            self.suggest(b, 0);
            self.suggest(a, 1);
            return;
        }
        if (self.target, self.source) != (a.id, b.id) {
            return;
        }
        ui.separator();
        let timed = self.time[1] != Axis::Row;
        kit::prop_w(ui, LABEL, "Zuordnen über", "Wie die Zeiten beider Dateien zusammenfinden", |ui| {
            kit::choice(ui, &mut self.mode, &[
                (Mode::Signals, "Ähnliches Signal", "Verschiebt die Quelle, bis sich beide Signale am besten decken."),
                (Mode::Clock, "Gleiche Uhrzeit", "Beide Uhren gehen gleich: Gleiche Zeit gehört zusammen. Die Quelle braucht dafür eine Zeitspalte."),
                (Mode::Span, "Gleiche Dauer", "Streckt oder staucht die Quelle, bis beide Messungen zugleich beginnen und enden."),
                (Mode::Hand, "Von Hand", "Beginn und Abtastrate selbst eintragen"),
            ])
        });
        if self.mode == Mode::Clock && !timed {
            self.mode = Mode::Span;
        }
        self.numbers_ui(ui, a, b);
        self.preview(ui, a, b);
        ui.separator();
        kit::prop_w(ui, LABEL, "Zwischenwerte", "Wie Werte zwischen zwei Messpunkten der Quelle entstehen", |ui| {
            kit::choice(ui, &mut self.between, &[
                (Between::Linear, "Linear", "Gerade zwischen zwei Messpunkten"),
                (Between::Smooth, "Glatt", "Glatte Kurve durch alle Messpunkte, ohne darüber hinauszuschwingen"),
                (Between::Mean, "Mittelwert", "Mittelt alle Werte um den Zeitpunkt. Sinnvoll, wenn die Quelle schneller misst als das Ziel."),
                (Between::Nearest, "Nächster Wert", "Für Zustände und Zähler, die keine Zwischenwerte kennen"),
            ])
        });
        let hint = "Was in Zeilen steht, die vor dem Beginn oder nach dem Ende der Quelle liegen";
        kit::prop_w(ui, LABEL, "Vor und nach Quelle", hint, |ui| {
            kit::choice(ui, &mut self.beyond, &[
                (Beyond::Empty, "Leer lassen", "Dort gibt es keine Messwerte der Quelle."),
                (Beyond::Hold, "Randwert halten", "Der erste und der letzte Wert gelten weiter."),
                (Beyond::Line, "Extrapolieren", "Führt den Verlauf am Rand als Gerade fort. Weit außerhalb ist das nur eine Schätzung."),
            ])
        });
        ui.add_space(4.0);
        ui.columns(2, |c| {
            c[0].label("Diese Spalten übernehmen");
            egui::ScrollArea::vertical().id_salt("spalten").max_height(104.0).auto_shrink([false, true]).show(&mut c[0], |ui| {
                for i in numbers(&b.view, self.time[1]) {
                    let s = b.view.col_src(i);
                    let mut on = self.cols.contains(&s);
                    if kit::check_row(ui, &mut on, &label(&b.view, i), "Angehakt: Diese Spalte kommt umgerechnet in die Zieldatei.").changed() {
                        self.cols.retain(|c| *c != s);
                        if on {
                            self.cols.push(s);
                        }
                    }
                }
            });
            self.show = self.show.filter(|c| self.cols.contains(c));
            let name = |c: ColSrc| b.view.col_pos(c).map_or(String::new(), |c| label(&b.view, c));
            const KEEP: &str = "Diagramm nicht ändern";
            let hint = "Zeichnet danach das Signal des Ziels über dieser Spalte, zum Beispiel einen Sensorwert über dem Weg der Prüfmaschine.";
            c[1].label("Danach X-Achse im Diagramm").on_hover_text(hint);
            kit::combo(&mut c[1], "danach", self.show.map_or(KEEP.into(), name), |ui| {
                ui.selectable_value(&mut self.show, None, KEEP);
                for s in &self.cols {
                    ui.selectable_value(&mut self.show, Some(*s), name(*s));
                }
            });
        });
    }

    /// Auswahl einer Seite; `true`, wenn die andere Datei gewählt wurde und beide tauschen.
    fn side(&mut self, ui: &mut Ui, docs: &[&Document], k: usize, d: &Document, name: &str) -> bool {
        let mut pick = None;
        let hint = ["Diese Datei bekommt die neuen Spalten und gibt Zeitpunkte und Abtastrate vor.", "Aus dieser Datei kommen die Werte."];
        kit::prop_w(ui, 60.0, name, hint[k], |ui| {
            kit::combo(ui, "datei", &d.name, |ui| {
                for o in docs.iter().filter(|o| o.ready()) {
                    if ui.selectable_label(o.id == d.id, &o.name).clicked() && o.id != d.id {
                        pick = Some(*o);
                    }
                }
            });
        });
        if let Some(o) = pick {
            if o.id == [self.source, self.target][k] {
                return true;
            }
            *(if k == 0 { &mut self.target } else { &mut self.source }) = o.id;
            self.suggest(o, k);
            return false;
        }
        if axis_picker(ui, "Zeit", &d.view, &mut self.time[k], ["Zeilennummer", "Keine (feste Abtastrate)"][k]) && k == 1 {
            self.search = self.time[1] == Axis::Row;
        }
        let at = d.view.col_pos(self.signal[k]);
        let hint = "Eine Größe, die sich in beiden Dateien gleichzeitig ändert, zum Beispiel Kraft und Dehnung. Die Einheiten dürfen verschieden sein.";
        kit::prop(ui, "Signal", hint, |ui| {
            kit::combo_open(ui, "signal", at.map_or("–".into(), |c| label(&d.view, c)), |ui| {
                if let Some(c) = column_list(ui, "signal", &d.view, at, &|c| d.view.kind(c) == Kind::Number) {
                    self.signal[k] = d.view.col_src(c);
                    ui.close();
                }
            });
        });
        false
    }

    /// Beginn und Abtastrate, gefunden oder eingetragen
    fn numbers_ui(&mut self, ui: &mut Ui, a: &Document, b: &Document) {
        let timed = self.time[1] != Axis::Row;
        let sec = seconds(&a.view, self.time[0]);
        let first = self.data.as_ref().and_then(|d| d.0.0.iter().copied().find(|v| v.is_finite())).unwrap_or(0.0);
        // In Sekunden, wo die Einheit der Zeit bekannt ist
        let k = sec.unwrap_or(1.0);
        // Während der Suche bleiben die Felder gesperrt, sonst überschriebe das Ergebnis die Eingabe.
        let idle = self.find.is_none() && self.data.is_some();
        ui.add_enabled_ui(idle, |ui| {
            ui.columns(2, |c| {
                let mut v = (self.map.start - first) * k;
                let hint = "So lange nach dem ersten Wert des Ziels beginnt die Quelle. Negativ heißt, dass sie früher beginnt.";
                kit::prop_w(&mut c[0], LABEL, "Beginn der Quelle", hint, |ui| {
                    let speed = (self.map.step * k).abs().max(1e-9);
                    let d = super::num(&mut v).speed(speed).max_decimals(4).suffix(if sec.is_some() { " s" } else { "" });
                    if kit::wide(ui, d).changed() {
                        (self.map.start, self.mode) = (first + v / k, Mode::Hand);
                    }
                });
                let (name, suffix, hint) = if timed {
                    ("Zeitfaktor", "", "1 heißt, dass beide Uhren gleich schnell gehen. Bei 1,01 dauert die Messung der Quelle auf der Uhr des Ziels 1 % länger.")
                } else if sec.is_some() {
                    ("Abtastrate", " Hz", "Werte der Quelle je Sekunde")
                } else {
                    ("Abtastrate", "", "Werte der Quelle je Zeiteinheit des Ziels")
                };
                let clocks = self.clocks(a, b);
                let turn = |v: f64| if timed { v / clocks } else { 1.0 / (v * k) };
                let back = |v: f64| if timed { v * clocks } else { 1.0 / (v * k) };
                let mut v = turn(self.map.step);
                kit::prop_w(&mut c[1], 80.0, name, hint, |ui| {
                    let free = self.mode == Mode::Signals;
                    let w = ui.available_width() - if free { 100.0 } else { 0.0 };
                    let speed = v.abs() * 1e-4;
                    let d = super::num(&mut v).speed(speed).range(1e-9..=1e12).max_decimals(5).suffix(suffix);
                    if ui.add_sized([w, kit::ROW - 2.0], d).changed() {
                        (self.map.step, self.search) = (back(v), false);
                        if !free {
                            self.mode = Mode::Hand;
                        }
                    }
                    if free {
                        let hint = "Findet neben dem Beginn auch diesen Wert. Ausgeschaltet gilt der eingetragene.";
                        kit::check(ui, &mut self.search, "mitsuchen", hint);
                    }
                });
            });
        });
    }

    fn preview(&mut self, ui: &mut Ui, a: &Document, b: &Document) {
        let dark = ui.visuals().dark_mode;
        let kind = a.view.axis_info(self.time[0]).map_or(Kind::Number, |i| i.1);
        let ink = [colors::series(0, dark), colors::series(1, dark)];
        // Nach jeder neuen Zuordnung zeigt die Vorschau wieder beide Messungen ganz.
        let m = self.judged.unwrap_or(self.map);
        Plot::new(("verknuepfen", &self.loaded, m.start.to_bits(), m.step.to_bits()))
            .height(170.0)
            .width(ui.available_width())
            .grid_color(grid_color(dark))
            .allow_scroll(false)
            .y_axis_min_width(56.0)
            .x_axis_formatter(move |m, r| fmt_mark(m, r, kind, short))
            .y_axis_formatter(|m, _| short(m.value))
            .show(ui, |p| {
                for (l, c) in self.lines.iter().zip(ink) {
                    p.line(Line::new("", PlotPoints::new(l.clone())).color(c).width(1.8));
                }
            });
        kit::row(ui, |ui| {
            for (k, d) in [a, b].into_iter().enumerate() {
                kit::swatch(ui, ink[k]);
                let n = d.view.col_pos(self.signal[k]).map_or(String::new(), |c| d.view.col_name(c));
                ui.label(if k == 1 { format!("{n} (auf das Ziel skaliert)") } else { n });
                ui.add_space(8.0);
            }
        });
        if let Some(e) = &self.error {
            kit::error(ui, e);
            return;
        }
        if self.busy() {
            kit::row(ui, |ui| {
                ui.spinner();
                let what = if self.load.is_some() { "Signale werden gelesen …" } else if self.find.is_some() { "Signale werden verglichen …" } else { "Spalten werden umgerechnet …" };
                ui.label(what);
            });
            return;
        }
        let Some(data) = self.data.clone() else { return };
        kit::note(ui, self.summary(&data, a));
        match self.hit {
            Some(h) if h.r.abs() >= 0.9 => kit::note(
                ui,
                format!(
                    "Übereinstimmung der Signale: {}. Ähnliche Versuche passen auch dann gut zusammen, wenn sie nicht \
                     zusammengehören: Achte darauf, dass beide Dateien vom selben Versuch stammen.",
                    percent(h.r.abs())
                ),
            ),
            Some(h) => kit::warn(
                ui,
                format!("Die Signale ähneln sich wenig (Übereinstimmung {}). Wähle andere Signale oder prüfe die Zuordnung.", percent(h.r.abs())),
            ),
            None => kit::warn(ui, "Die Messungen überlappen sich bei dieser Zuordnung nicht."),
        }
        if let Some(h) = self.hit.filter(|h| h.inside < 0.98) {
            kit::note(ui, format!("{} der Quelle liegen außerhalb der Messdauer des Ziels und fallen weg.", percent(1.0 - h.inside)));
        }
    }

    /// Umfang, Dauer und Abtastrate beider Messungen auf der Uhr des Ziels
    fn summary(&self, d: &Loaded, a: &Document) -> String {
        let sec = seconds(&a.view, self.time[0]);
        let one = |t: &[f64], step: f64| {
            let (lo, hi) = ends(t);
            let long = (hi - lo) * step * sec.unwrap_or(f64::NAN);
            let n = format!("{} Werte", super::app::thousands(t.len() as u64));
            if long > 0.0 { format!("{n} in {} s, {} Hz", short(long), short((t.len() - 1) as f64 / long)) } else { n }
        };
        let clock = a.view.axis_info(self.time[0]).is_some_and(|i| i.1.is_time());
        let start = if clock { format!(", ab {}", fmt_time(self.map.start, 0.001)) } else { String::new() };
        format!("Ziel: {} · Quelle: {}{start}", one(&d.0.0, 1.0), one(&d.1.0, self.map.step))
    }
}

/// Anteil in Prozent; knapp unter 100 % bleibt er darunter.
fn percent(v: f64) -> String {
    let d = if v > 0.99 { 2 } else { 0 };
    let f = 10f64.powi(d + 2);
    format!("{:.*} %", d as usize, (v * f).floor() / f * 100.0).replace('.', ",")
}

/// Lässt die Zeit bei 0 beginnen und liefert den früheren ersten Wert.
fn zero(t: &mut [f64]) -> f64 {
    let first = t.iter().copied().find(|v| v.is_finite()).unwrap_or(0.0);
    t.iter_mut().for_each(|t| *t -= first);
    first
}

/// Höchstens rund 4000 Punkte für die Vorschau, mit den Extremwerten jedes Abschnitts
pub fn thin(points: impl Iterator<Item = [f64; 2]>) -> Vec<[f64; 2]> {
    let all: Vec<[f64; 2]> = points.filter(|p| p[0].is_finite() && p[1].is_finite()).collect();
    let k = all.len().div_ceil(2000).max(1);
    if k < 3 {
        return all;
    }
    all.chunks(k)
        .flat_map(|c| {
            let by = |i: &usize, j: &usize| c[*i][1].total_cmp(&c[*j][1]);
            let (lo, hi) = ((0..c.len()).min_by(by).unwrap_or(0), (0..c.len()).max_by(by).unwrap_or(0));
            [c[lo.min(hi)], c[lo.max(hi)]]
        })
        .collect()
}
