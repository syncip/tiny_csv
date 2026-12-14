//! Einstellungen und Ergebnisse des Spektrums (FFT) in der Seitenleiste.

use super::{Chart, Form, fmt_num};
use crate::core::view::Axis;
use crate::dsp::{Detrend, Scale, SpecOpts, Window};
use crate::ui::{app::thousands, kit};
use eframe::egui::{self, RichText, Ui};
use egui_plot::{GridInput, GridMark};

impl Chart {
    /// Sind die Frequenzen dieser Kurven sicher in Hertz?
    fn hertz(&self, i: usize) -> bool {
        let s = &self.series[i];
        // „Zeit [s]“ ist keine Uhrzeit, zählt aber auch in Sekunden.
        let seconds = ["[s]", "(s)", "[sec]", "/s", " in s"].iter().any(|u| s.x_name.trim().to_lowercase().ends_with(u));
        s.x_kind.is_time() || s.rate.is_some() || seconds
    }

    pub(super) fn freq_label(&self, group: &[usize]) -> String {
        let hz = group.iter().all(|&i| self.hertz(i));
        if hz { "Frequenz [Hz]".into() } else { "Frequenz [1 / X-Einheit, bei Sekunden Hz]".into() }
    }

    /// Beschriftung der Y-Achse; ohne gemeinsame Spalte oder Einheit bleibt der Teil weg.
    pub(super) fn amp_label(&self, column: &str, unit: &str) -> String {
        let o = &self.spec;
        let name = match o.scale {
            Scale::Peak => "Amplitude",
            Scale::Rms => "Effektivwert",
            Scale::Density => "Leistungsdichte",
        };
        let name = if column.is_empty() { name.to_owned() } else { format!("{name} von {column}") };
        let unit = match (o.scale, unit) {
            (Scale::Density, "") => String::new(),
            (Scale::Density, u) => format!("({u})²/Hz"),
            (_, u) => u.to_owned(),
        };
        match (o.decibel, unit.is_empty()) {
            (true, true) => format!("{name} [dB]"),
            (true, false) => format!("{name} [dB, 0 dB = 1 {unit}]"),
            (false, true) => name,
            (false, false) => format!("{name} [{unit}]"),
        }
    }

    pub(super) fn spectrum_ui(&mut self, ui: &mut Ui, i: usize) {
        let before = self.spec.clone();
        let hz = if self.hertz(i) { " Hz" } else { "" };
        let mut all = false;
        let many = self.series.len() > 1;
        kit::section(ui, "spektrum", "Spektrum (FFT)", true, |ui| {
            let s = &mut self.series[i];
            let o = &mut self.spec;
            kit::note(ui, "Zeigt, welche Frequenzen in der Kurve stecken und wie stark sie sind.");
            let hint = "Wie viele Werte je Sekunde aufgezeichnet wurden. Davon hängt ab, wo die Frequenzen liegen.";
            kit::prop(ui, "Abtastrate", hint, |ui| {
                let mut auto = s.rate.is_none();
                if kit::check(ui, &mut auto, "aus X", "Berechnet die Aufzeichnungsfrequenz aus den X-Werten. Ausschalten, um sie selbst einzutragen.").changed() {
                    s.rate = if auto { None } else { Some(s.auto_rate.unwrap_or(1000.0)) };
                    s.stale = true;
                }
                match &mut s.rate {
                    Some(r) => s.stale |= kit::wide(ui, crate::ui::num(r).speed(1.0).range(1e-9..=1e12).suffix(" Hz")).changed(),
                    None => {
                        ui.label(s.auto_rate.map_or("unbekannt".into(), |r| format!("{}{hz}", fmt_num(r))));
                    }
                }
            });
            if s.x == Axis::Row && s.rate.is_none() {
                kit::warn(ui, "X ist die Zeilennummer. Trage die Abtastrate ein, sonst gelten die Frequenzen je Zeile.");
            }
            if many && kit::buttons(ui, &[("Abtastrate für alle Kurven", "Überträgt diese Abtastrate auf alle Kurven im Diagramm", true)]).is_some() {
                all = true;
            }

            let name = |w: Window| Window::ALL.iter().find(|x| x.0 == w).map_or("", |x| x.1);
            kit::prop(ui, "Fenster", "Blendet die Enden aus, damit Frequenzen nicht verschmieren", |ui| {
                kit::combo(ui, "fenster", name(o.window), |ui| {
                    for (w, n, hint) in Window::ALL {
                        ui.selectable_value(&mut o.window, w, n).on_hover_text(hint);
                    }
                });
            });
            let scales = [
                (Scale::Peak, "Amplitude (Scheitelwert)", "Eine Schwingung von ±3 erscheint mit 3."),
                (Scale::Rms, "Effektivwert (RMS)", "Eine Schwingung von ±3 erscheint mit 2,12."),
                (Scale::Density, "Leistungsdichte (PSD)", "Für Rauschen und Zufallsschwingungen: unabhängig von der Länge der Abschnitte"),
            ];
            kit::prop(ui, "Höhe", "Was die Y-Achse zeigt", |ui| {
                kit::combo(ui, "hoehe", scales.iter().find(|x| x.0 == o.scale).map_or("", |x| x.1), |ui| {
                    for (v, n, hint) in scales {
                        ui.selectable_value(&mut o.scale, v, n).on_hover_text(hint);
                    }
                });
            });
            kit::prop(ui, "Y-Achse", "Dezibel macht schwache Frequenzen neben starken sichtbar.", |ui| {
                kit::choice(ui, &mut o.decibel, &[(false, "Linear", ""), (true, "Dezibel", "")]);
            });
            kit::prop(ui, "X-Achse", "", |ui| {
                kit::choice(ui, &mut o.log, &[(false, "Linear", ""), (true, "Logarithmisch", "")]);
            });
            kit::prop(ui, "Abziehen", "Was vor der Rechnung aus jedem Abschnitt entfernt wird", |ui| {
                let items = [
                    (Detrend::None, "Nichts", "Der Gleichanteil erscheint bei 0."),
                    (Detrend::Mean, "Mittel", "Mittelwert abziehen"),
                    (Detrend::Line, "Gerade", "Auch eine gleichmäßige Drift entfernen"),
                ];
                kit::choice(ui, &mut o.detrend, &items);
            });

            let whole = |n: usize| if n == 0 { "So lang wie möglich".to_owned() } else { format!("{} Werte", thousands(n as u64)) };
            let hint = "Kurze Abschnitte werden gemittelt: weniger Rauschen, aber gröbere Frequenzen. Lange trennen nahe Frequenzen besser.";
            kit::prop(ui, "Abschnitt", hint, |ui| {
                let rate = s.rate.or(s.auto_rate);
                kit::combo(ui, "abschnitt", whole(o.segment), |ui| {
                    for n in std::iter::once(0).chain((7..=20).map(|k| 1 << k)) {
                        let step = rate.filter(|_| n > 0).map_or(String::new(), |r| format!("   alle {}{hz}", fmt_num(r / n as f64)));
                        ui.selectable_value(&mut o.segment, n, whole(n) + &step);
                    }
                });
            });
            kit::prop(ui, "Überlappung", "Um wie viel sich benachbarte Abschnitte überdecken. Üblich sind 50 %.", |ui| {
                kit::wide(ui, crate::ui::num(&mut o.overlap).speed(1.0).range(0.0..=95.0).suffix(" %"));
            });

            let top = s.rate.or(s.auto_rate).unwrap_or(2.0) / 2.0;
            let mut on = o.band.is_some();
            let hint = "Begrenzt Diagramm und Liste der stärksten Frequenzen auf einen Bereich.";
            if kit::check_row(ui, &mut on, "Nur diese Frequenzen zeigen", hint).changed() {
                o.band = on.then_some([0.0, top]);
            }
            if let Some(b) = &mut o.band {
                kit::span(ui, |ui, k| ui.add(crate::ui::num(&mut b[k]).speed(top / 500.0).range(0.0..=1e12).max_decimals(6).suffix(hz)));
            }
            let mut on = o.part.is_some();
            let hint = "Nur ein Stück der Messung auswerten. Gezählt wird ab dem ersten X, bei Uhrzeiten in Sekunden.";
            if kit::check_row(ui, &mut on, "Nur ein Teil der Messung", hint).changed() {
                let len = s.curve.as_ref().and_then(|c| c.bounds).map_or(1.0, |b| b[1] - b[0]);
                o.part = on.then_some([0.0, len]);
            }
            if let Some(p) = &mut o.part {
                let speed = ((p[1] - p[0]).abs() / 500.0).max(1e-6);
                kit::span(ui, |ui, k| ui.add(crate::ui::num(&mut p[k]).speed(speed).max_decimals(6)).on_hover_text(hint));
            }
            let basic = SpecOpts::default();
            if kit::buttons(ui, &[("Standardwerte", "Alle Einstellungen außer der Abtastrate zurücksetzen", *o != basic)]).is_some() {
                *o = basic;
            }

            if s.unsettled(Form::Spectrum) {
                ui.add(egui::Spinner::new().size(14.0));
                return;
            }
            let r = match &s.spec_info {
                Some(Ok(r)) => r,
                Some(Err(e)) => return kit::warn(ui, e),
                None => return,
            };
            ui.add_space(4.0);
            ui.label(RichText::new("Stärkste Frequenzen").font(kit::bold(12.5)));
            let unit = if o.decibel { " dB" } else { "" };
            for [f, a] in &r.peaks {
                kit::value(ui, &format!("{}{hz}", fmt_num(*f)), &format!("{}{unit}", fmt_num(*a)));
            }
            if r.peaks.is_empty() {
                kit::note(ui, "Keine Schwingung gefunden.");
            }
            ui.add_space(4.0);
            ui.label(RichText::new("Grenzen der Messung").font(kit::bold(12.5)));
            let value = |ui: &mut Ui, name: &str, text: String, hint: &str| {
                ui.scope(|ui| kit::value(ui, name, &text)).response.on_hover_text(hint);
            };
            value(ui, "Höchste Frequenz", format!("{}{hz}", fmt_num(r.rate / 2.0)), "Halbe Abtastrate. Schnellere Schwingungen erscheinen als falsche, tiefere Frequenz.");
            value(ui, "Abstand der Linien", format!("{}{hz}", fmt_num(r.rate / r.n as f64)), "Abtastrate durch Werte je Abschnitt. Näher benachbarte Frequenzen lassen sich nicht trennen.");
            value(ui, "Gemittelte Abschnitte", thousands(r.parts as u64), "Mehr Abschnitte glätten das Rauschen.");
            if r.uneven > 0.01 {
                let p = fmt_num((r.uneven * 100.0).round().max(1.0));
                kit::warn(ui, format!("{p} % der Abstände in X sind ungleich. Die FFT nimmt gleiche Abstände an, die Frequenzen sind deshalb ungenau."));
            }
        });
        if all {
            let (rate, auto) = (self.series[i].rate, self.series[i].auto_rate);
            for o in &mut self.series {
                let new = rate.or(if o.auto_rate == auto { None } else { auto });
                if o.rate != new {
                    (o.rate, o.stale) = (new, true);
                }
            }
        }
        if self.spec != before {
            self.paused = false;
            self.fit = true;
        }
    }
}

/// Teilstriche einer logarithmischen Achse; `i` zählt in Zehnerpotenzen.
pub(super) fn decades(i: GridInput) -> Vec<GridMark> {
    let (a, b) = (i.bounds.0.max(-30.0), i.bounds.1.min(30.0));
    let mut out = vec![];
    for d in a.floor() as i32..=b.ceil() as i32 {
        for k in 1..10 {
            let step_size = match k {
                1 => 1.0,
                2 | 5 => 0.3,
                _ => 0.05,
            };
            out.push(GridMark { value: d as f64 + (k as f64).log10(), step_size });
        }
    }
    out.retain(|m| m.value >= a && m.value <= b);
    out
}
