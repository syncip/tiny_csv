//! Vorverarbeitung von Messkurven.
//!
//! Alle Filter sind nullphasig (vorwärts und rückwärts), Kurven werden also nicht verschoben.
//! Lücken (NaN) werden für die Rechnung linear überbrückt und danach wiederhergestellt.

use crate::core::job::Progress;
use rustfft::{FftPlanner, num_complex::Complex64};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;
use std::sync::atomic::Ordering::Relaxed;

/// Auswahl von Messwerten: alle in einem X-Bereich, auf Wunsch auch in Y begrenzt.
/// Sind Anfang und Ende in X gleich, ist der nächstgelegene einzelne Messwert gemeint.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub x: [f64; 2],
    pub y: Option<[f64; 2]>,
}

impl Area {
    pub fn point(x: f64, y: f64) -> Self {
        Self { x: [x, x], y: Some([y, y]) }
    }

    /// Rahmen zwischen zwei gegenüberliegenden Ecken
    pub fn frame(a: [f64; 2], b: [f64; 2]) -> Self {
        Self { x: [a[0].min(b[0]), a[0].max(b[0])], y: Some([a[1].min(b[1]), a[1].max(b[1])]) }
    }

    pub fn is_point(&self) -> bool {
        self.x[0] == self.x[1]
    }

    pub fn span(&self) -> [f64; 2] {
        [self.x[0].min(self.x[1]), self.x[0].max(self.x[1])]
    }
}

/// Anzahl und Mittelwert der ausgewählten Messwerte. Mehrfach gewählte zählen einmal.
pub fn picked(x: &[f64], y: &[f64], areas: &[Area]) -> Option<(usize, f64)> {
    picked_at(x, y, areas).map(|(n, [_, m])| (n, m))
}

/// Wie `picked`, mit den Mittelwerten in X und Y
fn picked_at(x: &[f64], y: &[f64], areas: &[Area]) -> Option<(usize, [f64; 2])> {
    let ok = |i: &usize| x[*i].is_finite() && y[*i].is_finite();
    let len = x.len().min(y.len());
    let (points, frames): (Vec<&Area>, Vec<&Area>) = areas.iter().partition(|a| a.is_point());
    let mut single = vec![];
    if !points.is_empty() {
        let (lo, hi) = (0..len).filter(ok).fold((f64::INFINITY, f64::NEG_INFINITY), |s, i| (s.0.min(x[i]), s.1.max(x[i])));
        for a in points.iter().filter(|a| a.x[0] >= lo && a.x[0] <= hi) {
            let far = |i: usize| ((x[i] - a.x[0]).abs(), a.y.map_or(0.0, |[p, q]| (y[i] - (p + q) / 2.0).abs()));
            let near = (0..len).filter(ok).map(|i| (far(i), i)).min_by(|(a, _), (b, _)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
            single.extend(near.map(|m| m.1));
        }
    }
    let inside = |i: usize| {
        frames.iter().any(|a| {
            let [lo, hi] = a.span();
            x[i] >= lo && x[i] <= hi && a.y.is_none_or(|[p, q]| y[i] >= p && y[i] <= q)
        })
    };
    let (n, m) = mean_at(x, y, (0..len).filter(ok).filter(|&i| inside(i) || single.contains(&i)));
    (n > 0).then_some((n, m))
}

/// Anzahl und laufender Mittelwert in X und Y, damit große Nullpunkte keine Stellen kosten
fn mean_at(x: &[f64], y: &[f64], at: impl Iterator<Item = usize>) -> (usize, [f64; 2]) {
    at.fold((0, [0.0; 2]), |(n, m), i| {
        let k = (n + 1) as f64;
        (n + 1, [m[0] + (x[i] - m[0]) / k, m[1] + (y[i] - m[1]) / k])
    })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ZeroRef {
    /// Mittelwert der ersten n Werte
    FirstN(usize),
    /// Mittelwert der ausgewählten Bereiche und Punkte; ohne Auswahl bleibt alles, wie es ist
    Areas(Vec<Area>),
    Mean,
    Min,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Step {
    Zero(ZeroRef),
    MovingAvg(usize),
    Median(usize),
    SavGol {
        window: usize,
        order: usize,
    },
    Lowpass {
        hz: f64,
        order: usize,
    },
    Highpass {
        hz: f64,
        order: usize,
    },
    Bandpass {
        lo: f64,
        hi: f64,
        order: usize,
    },
    /// Sperrt einen Frequenzbereich, z. B. Netzbrummen
    Bandstop {
        lo: f64,
        hi: f64,
        order: usize,
    },
    /// Gewicht des neuen Werts
    Exponential(f64),
    /// Ersetzt Werte, die um mehr als `sigma` Streuungen vom Median abweichen
    Hampel {
        window: usize,
        sigma: f64,
    },
    Rms(usize),
    Abs,
    Normalize,
    Scale {
        factor: f64,
        offset: f64,
    },
    Detrend,
    Derivative,
    Integral,
    /// Überbrückt Lücken geradlinig bis zu dieser Zahl fehlender Werte
    Connect(usize),
}

impl Step {
    pub const ALL: [(&'static str, Step); 18] = [
        ("Gleitender Mittelwert", Step::MovingAvg(11)),
        ("Savitzky-Golay", Step::SavGol { window: 21, order: 3 }),
        ("Exponentielle Glättung", Step::Exponential(0.2)),
        ("Median", Step::Median(5)),
        ("Ausreißer entfernen", Step::Hampel { window: 11, sigma: 3.0 }),
        ("Tiefpass", Step::Lowpass { hz: 10.0, order: 4 }),
        ("Hochpass", Step::Highpass { hz: 1.0, order: 4 }),
        ("Bandpass", Step::Bandpass { lo: 1.0, hi: 10.0, order: 2 }),
        ("Bandsperre", Step::Bandstop { lo: 45.0, hi: 55.0, order: 2 }),
        ("Nullabgleich", Step::Zero(ZeroRef::FirstN(100))),
        ("Trend entfernen", Step::Detrend),
        ("Lücken verbinden", Step::Connect(10)),
        ("Skalieren", Step::Scale { factor: 1.0, offset: 0.0 }),
        ("Auf 0 bis 1 normieren", Step::Normalize),
        ("Betrag", Step::Abs),
        ("Gleitender Effektivwert", Step::Rms(101)),
        ("Ableitung", Step::Derivative),
        ("Integral", Step::Integral),
    ];
    /// Überschrift und Zahl der Einträge aus `ALL` im Menü
    pub const GROUPS: [(&'static str, usize); 4] = [("Glätten", 5), ("Frequenzfilter", 4), ("Anpassen", 6), ("Umrechnen", 3)];

    /// Grenzfrequenzen passend zur Abtastrate, damit ein neuer Filter sofort wirkt.
    pub fn tuned(mut self, rate: Option<f64>) -> Self {
        let Some(rate) = rate.filter(|r| r.is_finite() && *r > 0.0) else { return self };
        let nice = |v: f64| {
            let d = 10f64.powf(v.log10().floor());
            (v / d).round() * d
        };
        match &mut self {
            Step::Lowpass { hz, .. } => *hz = nice(rate / 20.0),
            Step::Highpass { hz, .. } => *hz = nice(rate / 200.0),
            Step::Bandpass { lo, hi, .. } => (*lo, *hi) = (nice(rate / 200.0), nice(rate / 20.0)),
            Step::Bandstop { lo, hi, .. } if rate / 2.0 <= 55.0 => (*lo, *hi) = (nice(rate / 20.0), nice(rate / 10.0)),
            _ => {}
        }
        self
    }

    pub fn name(&self) -> &'static str {
        let same = |s: &Step| std::mem::discriminant(s) == std::mem::discriminant(self);
        Self::ALL.iter().find(|(_, s)| same(s)).map_or("", |(n, _)| n)
    }

    /// Name mit allen Einstellungen, fürs Protokoll
    pub fn describe(&self) -> String {
        let with = match self {
            Step::Zero(ZeroRef::FirstN(n)) => format!("Mittel der ersten {n} Werte"),
            Step::Zero(ZeroRef::Areas(l)) => format!("Mittel aus {} ausgewählten Bereichen", l.len()),
            Step::Zero(ZeroRef::Mean) => "Mittelwert".into(),
            Step::Zero(ZeroRef::Min) => "Minimum".into(),
            Step::MovingAvg(n) | Step::Median(n) | Step::Rms(n) => format!("Fenster {n} Werte"),
            Step::SavGol { window, order } => format!("Fenster {window} Werte, Ordnung {order}"),
            Step::Lowpass { hz, order } | Step::Highpass { hz, order } => format!("{hz} Hz, Ordnung {order}"),
            Step::Bandpass { lo, hi, order } | Step::Bandstop { lo, hi, order } => format!("{lo} bis {hi} Hz, Ordnung {order}"),
            Step::Exponential(a) => format!("Gewicht {a}"),
            Step::Hampel { window, sigma } => format!("Fenster {window} Werte, Schwelle {sigma} Streuungen"),
            Step::Scale { factor, offset } => format!("Faktor {factor}, Versatz {offset}"),
            Step::Connect(n) => format!("bis {n} Werte"),
            Step::Abs | Step::Normalize | Step::Detrend | Step::Derivative | Step::Integral => return self.name().into(),
        };
        format!("{} ({with})", self.name())
    }

    pub fn needs_rate(&self) -> bool {
        matches!(self, Step::Lowpass { .. } | Step::Highpass { .. } | Step::Bandpass { .. } | Step::Bandstop { .. })
    }
}

/// Abtastrate aus dem Median der X-Abstände.
pub fn sample_rate(x: &[f64]) -> Option<f64> {
    let stride = (x.len() / 10_000).max(1);
    let mut d: Vec<f64> = x.windows(2).step_by(stride).map(|w| w[1] - w[0]).filter(|d| d.is_finite() && *d > 0.0).collect();
    if d.is_empty() {
        return None;
    }
    let m = d.len() / 2;
    let med = *d.select_nth_unstable_by(m, f64::total_cmp).1;
    Some(1.0 / med)
}

/// Wendet die Schritte der Reihe nach an. `rate` in Werten je X-Einheit.
pub fn apply(x: &[f64], y: &mut Vec<f64>, steps: &[Step], rate: f64) -> Result<(), String> {
    apply_in(x, y, steps, rate, &Progress::default())
}

/// Wie `apply`, meldet aber jeden fertigen Schritt.
pub fn apply_in(x: &[f64], y: &mut Vec<f64>, steps: &[Step], rate: f64, p: &Progress) -> Result<(), String> {
    apply_zero(x, y, steps, rate, p).map(|_| ())
}

/// Der letzte Nullabgleich, der wirkt; ohne gewählte Werte wirkt er nicht.
pub fn last_zero(steps: &[Step]) -> Option<&ZeroRef> {
    steps.iter().rev().find_map(|s| match s {
        Step::Zero(ZeroRef::Areas(a)) if a.is_empty() => None,
        Step::Zero(z) => Some(z),
        _ => None,
    })
}

/// Wie `apply_in`. Liefert, wo in X der letzte Nullabgleich seine Werte hat: Dort liegt die Null der Kurve.
pub fn apply_zero(x: &[f64], y: &mut Vec<f64>, steps: &[Step], rate: f64, p: &Progress) -> Result<Option<f64>, String> {
    let mut zero = None;
    p.total.fetch_add(steps.len() as u64, Relaxed);
    let mut gaps: Vec<bool> = y.iter().map(|v| !v.is_finite()).collect();
    if steps.is_empty() || !fill_gaps(y) {
        return Ok(None);
    }
    for s in steps {
        if p.cancelled() {
            return Err("Abgebrochen".into());
        }
        match s.clone() {
            Step::Zero(r) => {
                // Für die Höhe zählt auch ein Wert ohne lesbares X, für den Ort der Null nicht.
                let pick = |sel: &dyn Fn(usize) -> bool| {
                    let at = || (0..y.len()).filter(|i| !gaps[*i] && sel(*i));
                    let (n, m) = mean_at(y, y, at());
                    let place = mean_at(x, y, at().filter(|i| x.get(*i).is_some_and(|x| x.is_finite())));
                    if n > 0 { Ok([if place.0 > 0 { place.1[0] } else { f64::NAN }, m[1]]) } else { Err("Nullabgleich: keine Werte im Bereich".to_owned()) }
                };
                let none = matches!(&r, ZeroRef::Areas(a) if a.is_empty());
                let [at, z] = match r {
                    ZeroRef::FirstN(n) => {
                        let first = gaps.iter().position(|g| !g).unwrap_or(0);
                        pick(&|i| i < first + n.max(1))?
                    }
                    ZeroRef::Areas(list) if list.is_empty() => [0.0; 2],
                    ZeroRef::Areas(list) => {
                        // Überbrückte Lücken sind keine Messwerte.
                        let real: Vec<f64> = y.iter().zip(&gaps).map(|(v, g)| if *g { f64::NAN } else { *v }).collect();
                        picked_at(x, &real, &list).ok_or("Nullabgleich: In den gewählten Bereichen liegen keine Messwerte")?.1
                    }
                    ZeroRef::Mean => pick(&|_| true)?,
                    ZeroRef::Min => {
                        let low = (0..y.len()).min_by(|a, b| y[*a].total_cmp(&y[*b])).unwrap_or(0);
                        [x.get(low).copied().unwrap_or(f64::NAN), y[low]]
                    }
                };
                if !none {
                    zero = Some(at).filter(|x| x.is_finite());
                }
                y.iter_mut().for_each(|v| *v -= z);
            }
            Step::MovingAvg(n) => *y = moving_avg(y, n),
            Step::Median(n) => *y = median(y, n),
            Step::SavGol { window, order } => *y = savgol(y, window, order),
            Step::Lowpass { hz, order } => filtfilt(y, &butter(hz, rate, order, false)?),
            Step::Highpass { hz, order } => filtfilt(y, &butter(hz, rate, order, true)?),
            Step::Bandpass { lo, hi, order } => {
                if lo >= hi {
                    return Err("Bandpass: untere Grenze muss kleiner als die obere sein".into());
                }
                filtfilt(y, &butter(lo, rate, order, true)?);
                filtfilt(y, &butter(hi, rate, order, false)?);
            }
            Step::Bandstop { lo, hi, order } => {
                if lo >= hi {
                    return Err("Bandsperre: untere Grenze muss kleiner als die obere sein".into());
                }
                filtfilt(y, &bandstop(lo, hi, rate, order)?);
            }
            Step::Exponential(a) => {
                let a = a.clamp(1e-6, 1.0);
                let mut s = y[0];
                y.iter_mut().for_each(|v| {
                    s += a * (*v - s);
                    *v = s;
                });
            }
            Step::Hampel { window, sigma } => {
                let mid = median(y, window);
                let dev: Vec<f64> = y.iter().zip(&mid).map(|(a, b)| (a - b).abs()).collect();
                let mad = median(&dev, window);
                for i in 0..y.len() {
                    if dev[i] > sigma * 1.4826 * mad[i] {
                        y[i] = mid[i];
                    }
                }
            }
            Step::Rms(n) => {
                let sq: Vec<f64> = y.iter().map(|v| v * v).collect();
                *y = moving_avg(&sq, n).into_iter().map(|v| v.max(0.0).sqrt()).collect();
            }
            // Überbrückt sind sie schon; hier bleiben sie nur stehen. Am Rand fehlt ein Nachbar.
            Step::Connect(n) => {
                let mut i = 0;
                while i < gaps.len() {
                    let end = i + gaps[i..].iter().take_while(|g| **g).count();
                    if i > 0 && end < gaps.len() && end - i <= n {
                        gaps[i..end].fill(false);
                    }
                    i = end + 1;
                }
            }
            Step::Abs => y.iter_mut().for_each(|v| *v = v.abs()),
            Step::Normalize => {
                let (a, b) = y.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |s, v| (s.0.min(*v), s.1.max(*v)));
                if b > a {
                    y.iter_mut().for_each(|v| *v = (*v - a) / (b - a));
                }
            }
            Step::Scale { factor, offset } => y.iter_mut().for_each(|v| *v = *v * factor + offset),
            Step::Detrend => {
                let (a, b) = line_fit(x, y);
                y.iter_mut().zip(x).for_each(|(v, x)| *v -= a + b * x);
            }
            Step::Derivative => *y = derivative(x, y),
            Step::Integral => {
                let mut sum = 0.0;
                let mut prev = y[0];
                for i in 0..y.len() {
                    let v = y[i];
                    let dx = if i > 0 { x[i] - x[i - 1] } else { 0.0 };
                    if dx.is_finite() {
                        sum += (v + prev) / 2.0 * dx;
                    }
                    prev = v;
                    y[i] = sum;
                }
            }
        }
        p.add(1);
    }
    for (v, g) in y.iter_mut().zip(&gaps) {
        if *g {
            *v = f64::NAN;
        }
    }
    Ok(zero)
}

/// Fensterfunktion: blendet die Enden jedes Abschnitts aus, damit Frequenzen nicht verschmieren.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Window {
    Hann,
    Hamming,
    Blackman,
    Flattop,
    Rect,
}

impl Window {
    pub const ALL: [(Self, &'static str, &'static str); 5] = [
        (Self::Hann, "Hann", "Guter Standard für fast alle Messungen"),
        (Self::Hamming, "Hamming", "Trennt nah benachbarte Frequenzen etwas besser"),
        (Self::Blackman, "Blackman", "Für schwache Frequenzen neben sehr starken"),
        (Self::Flattop, "Flattop", "Zeigt die Höhe einer Schwingung am genauesten, dafür breitere Spitzen"),
        (Self::Rect, "Rechteck (kein Fenster)", "Schmalste Spitzen. Genau nur, wenn ganze Perioden aufgezeichnet sind."),
    ];

    fn at(self, i: usize, n: usize) -> f64 {
        let t = 2.0 * PI * i as f64 / n as f64;
        let cosines = |a: &[f64]| a.iter().enumerate().map(|(k, a)| if k % 2 == 0 { *a } else { -a } * (k as f64 * t).cos()).sum();
        match self {
            Self::Hann => cosines(&[0.5, 0.5]),
            Self::Hamming => cosines(&[0.54, 0.46]),
            Self::Blackman => cosines(&[0.42, 0.5, 0.08]),
            Self::Flattop => cosines(&[0.21557895, 0.41663158, 0.277263158, 0.083578947, 0.006947368]),
            Self::Rect => 1.0,
        }
    }
}

/// Was das Spektrum in Y zeigt
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Scale {
    /// Scheitelwert einer Schwingung
    Peak,
    Rms,
    /// Leistungsdichte
    Density,
}

/// Was vor der Rechnung abgezogen wird
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Detrend {
    None,
    Mean,
    Line,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SpecOpts {
    pub window: Window,
    pub scale: Scale,
    pub decibel: bool,
    pub detrend: Detrend,
    /// Werte je Abschnitt; 0 heißt: so lang wie möglich
    pub segment: usize,
    /// Überlappung der Abschnitte in Prozent
    pub overlap: f64,
    /// Nur diese Frequenzen zeigen
    pub band: Option<[f64; 2]>,
    /// Nur dieser Teil der Messung, in X ab dem ersten Wert
    pub part: Option<[f64; 2]>,
    /// Frequenzachse logarithmisch
    pub log: bool,
}

impl Default for SpecOpts {
    fn default() -> Self {
        Self {
            window: Window::Hann,
            scale: Scale::Peak,
            decibel: false,
            detrend: Detrend::Mean,
            segment: 0,
            overlap: 50.0,
            band: None,
            part: None,
            log: false,
        }
    }
}

/// Längster Abschnitt ohne Vorgabe. Noch längere Reihen werden abschnittsweise gemittelt.
const LONGEST: usize = 1 << 18;

#[derive(Clone, Debug)]
pub struct Spectrum {
    pub freq: Vec<f64>,
    pub amp: Vec<f64>,
    /// Werte je Abschnitt
    pub n: usize,
    /// Zahl der gemittelten Abschnitte
    pub parts: usize,
    /// Verwendete Abtastrate
    pub rate: f64,
    /// Die stärksten Frequenzen, die stärkste zuerst
    pub peaks: Vec<[f64; 2]>,
    /// Anteil der X-Abstände, die mehr als 10 % vom üblichen abweichen
    pub uneven: f64,
}

/// Spektrum einer Messreihe über die schnelle Fouriertransformation (Welch-Verfahren).
/// `x` dient nur zum Ausschneiden eines Teils und zum Prüfen der Abstände.
pub fn spectrum(x: &[f64], y: &[f64], rate: f64, o: &SpecOpts, p: &Progress) -> Result<Spectrum, String> {
    if !(rate.is_finite() && rate > 0.0) {
        return Err("Die Abtastrate ist unbekannt. Trage sie von Hand ein.".into());
    }
    let mut range = 0..y.len();
    if let (Some([a, b]), Some(x0)) = (o.part, x.iter().copied().find(|v| v.is_finite())) {
        let inside = |v: &f64| *v - x0 >= a.min(b) && *v - x0 <= a.max(b);
        let first = x.iter().position(inside).unwrap_or(0);
        range = first..x.iter().rposition(inside).map_or(0, |l| l + 1).max(first).min(y.len()).max(first);
    }
    let x = x.get(range.clone()).unwrap_or_default();
    let mut y = y[range].to_vec();
    if y.len() < 4 || !fill_gaps(&mut y) {
        return Err("Dafür gibt es hier zu wenige Werte.".into());
    }
    let usual = sample_rate(x).map_or(f64::NAN, |r| 1.0 / r);
    let steps = x.windows(2).map(|w| w[1] - w[0]);
    let odd = steps.filter(|d| !((d - usual).abs() <= 0.1 * usual)).count();
    let uneven = if x.len() > 1 && usual.is_finite() { odd as f64 / (x.len() - 1) as f64 } else { 0.0 };

    let n = y.len().min(if o.segment == 0 { LONGEST } else { o.segment.max(4) });
    let hop = ((n as f64 * (1.0 - o.overlap.clamp(0.0, 95.0) / 100.0)).round() as usize).max(1);
    let fft = FftPlanner::new().plan_fft_forward(n);
    let win: Vec<f64> = (0..n).map(|i| o.window.at(i, n)).collect();
    let mut sum = vec![0.0; n / 2 + 1];
    let starts: Vec<usize> = (0..=y.len() - n).step_by(hop).collect();
    p.total.store(starts.len() as u64, Relaxed);
    let mid = (n - 1) as f64 / 2.0;
    let spread: f64 = (0..n).map(|i| (i as f64 - mid).powi(2)).sum();
    for a in &starts {
        if p.cancelled() {
            return Err("Abgebrochen".into());
        }
        let s = &y[*a..a + n];
        let m = if o.detrend == Detrend::None { 0.0 } else { s.iter().sum::<f64>() / n as f64 };
        let k = if o.detrend == Detrend::Line { s.iter().enumerate().map(|(i, v)| (i as f64 - mid) * (v - m)).sum::<f64>() / spread } else { 0.0 };
        let mut c: Vec<Complex64> =
            s.iter().zip(&win).enumerate().map(|(i, (v, w))| Complex64::new((v - m - k * (i as f64 - mid)) * w, 0.0)).collect();
        fft.process(&mut c);
        sum.iter_mut().zip(&c).for_each(|(s, c)| *s += c.norm_sqr());
        p.add(1);
    }
    let parts = starts.len();
    let (total, power) = (win.iter().sum::<f64>(), win.iter().map(|w| w * w).sum::<f64>());
    let mut freq = Vec::with_capacity(sum.len());
    let mut amp = Vec::with_capacity(sum.len());
    for (i, s) in sum.iter().enumerate() {
        let s = s / parts as f64;
        // Gleichanteil und halbe Abtastrate gibt es nur einmal, alle anderen Frequenzen doppelt.
        let single = i == 0 || 2 * i == n;
        freq.push(i as f64 * rate / n as f64);
        amp.push(match o.scale {
            Scale::Peak => s.sqrt() / total * if single { 1.0 } else { 2.0 },
            Scale::Rms => s.sqrt() / total * if single { 1.0 } else { std::f64::consts::SQRT_2 },
            Scale::Density => s / (rate * power) * if single { 1.0 } else { 2.0 },
        });
    }
    // Ohne Gleichanteil wäre die Null nur Rundungsrest; im Logarithmus zerstörte sie die Skala.
    let skip = (o.log || o.decibel && o.detrend != Detrend::None) as usize;
    let keep = |f: f64| o.band.is_none_or(|[a, b]| f >= a.min(b) && f <= a.max(b));
    let first = (skip..freq.len()).find(|i| keep(freq[*i])).unwrap_or(freq.len());
    let end = freq.iter().rposition(|f| keep(*f)).map_or(0, |l| l + 1).max(first);
    let (freq, mut amp) = (freq[first..end].to_vec(), amp[first..end].to_vec());
    if freq.is_empty() {
        return Err(format!("In diesem Frequenzbereich liegt nichts. Möglich sind 0 bis {} Hz.", rate / 2.0).replace('.', ","));
    }
    let mut peaks = peaks(&freq, &amp, 5);
    if o.decibel {
        let k = if o.scale == Scale::Density { 10.0 } else { 20.0 };
        let top = amp.iter().copied().fold(0.0, f64::max);
        let db = |v: f64| if top > 0.0 { k * v.max(top * 10f64.powf(-200.0 / k)).log10() } else { f64::NAN };
        amp.iter_mut().for_each(|v| *v = db(*v));
        peaks.iter_mut().for_each(|q| q[1] = db(q[1]));
    }
    Ok(Spectrum { freq, amp, n, parts, rate, peaks, uneven })
}

/// Höchste Spitzen. Nebenmaxima im Abstand weniger Linien gehören zur selben Schwingung.
fn peaks(f: &[f64], a: &[f64], most: usize) -> Vec<[f64; 2]> {
    let at = |i: usize| a.get(i).copied().unwrap_or(0.0);
    let mut top: Vec<usize> = (0..a.len()).filter(|&i| at(i) > 0.0 && at(i) >= at(i + 1) && (i == 0 || at(i) > at(i - 1))).collect();
    top.sort_unstable_by(|p, q| a[*q].total_cmp(&a[*p]));
    let mut out: Vec<usize> = vec![];
    for i in top {
        if out.len() == most {
            break;
        }
        if out.iter().all(|o| o.abs_diff(i) > 4) {
            out.push(i);
        }
    }
    out.into_iter().map(|i| [f[i], a[i]]).collect()
}

/// Überbrückt Lücken linear. `false`, wenn kein einziger Wert gültig ist.
pub fn fill_gaps(y: &mut [f64]) -> bool {
    let Some(first) = y.iter().position(|v| v.is_finite()) else { return false };
    let v0 = y[first];
    y[..first].fill(v0);
    let mut last = first;
    for i in first + 1..y.len() {
        if y[i].is_finite() {
            let (a, b, n) = (y[last], y[i], (i - last) as f64);
            for k in last + 1..i {
                y[k] = a + (b - a) * (k - last) as f64 / n;
            }
            last = i;
        }
    }
    let v = y[last];
    y[last + 1..].fill(v);
    true
}

/// Zentriert; am Rand schrumpft das Fenster symmetrisch.
pub fn moving_avg(y: &[f64], window: usize) -> Vec<f64> {
    let half = window.max(1) / 2;
    let n = y.len();
    let mut sum = Vec::with_capacity(n + 1);
    sum.push(0.0);
    let mean = y.iter().sum::<f64>() / n.max(1) as f64; // hält die Summen klein
    for v in y {
        sum.push(sum.last().unwrap() + v - mean);
    }
    (0..n)
        .map(|i| {
            let h = half.min(i).min(n - 1 - i);
            (sum[i + h + 1] - sum[i - h]) / (2 * h + 1) as f64 + mean
        })
        .collect()
}

pub fn median(y: &[f64], window: usize) -> Vec<f64> {
    let half = window.max(1) / 2;
    let n = y.len();
    let mut win: Vec<f64> = Vec::with_capacity(2 * half + 1); // sortiert
    let pos = |w: &Vec<f64>, v: f64| w.partition_point(|x| x.total_cmp(&v).is_lt());
    let (mut lo, mut hi) = (0, 0);
    (0..n)
        .map(|i| {
            let h = half.min(i).min(n - 1 - i);
            while hi < i + h + 1 {
                let p = pos(&win, y[hi]);
                win.insert(p, y[hi]);
                hi += 1;
            }
            while lo < i - h {
                win.remove(pos(&win, y[lo]));
                lo += 1;
            }
            while hi > i + h + 1 {
                hi -= 1;
                win.remove(pos(&win, y[hi]));
            }
            win[win.len() / 2]
        })
        .collect()
}

/// Löst ein kleines lineares Gleichungssystem (Gauß mit Pivotisierung).
fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Vec<f64> {
    let n = b.len();
    for c in 0..n {
        let p = (c..n).max_by(|&i, &j| a[i][c].abs().total_cmp(&a[j][c].abs())).unwrap();
        a.swap(c, p);
        b.swap(c, p);
        for r in c + 1..n {
            let f = a[r][c] / a[c][c];
            for k in c..n {
                a[r][k] -= f * a[c][k];
            }
            b[r] -= f * b[c];
        }
    }
    for c in (0..n).rev() {
        for k in c + 1..n {
            b[c] -= a[c][k] * b[k];
        }
        b[c] /= a[c][c];
    }
    b
}

/// Gewichte des Ausgleichspolynoms, ausgewertet an Position `at` (−1…1) im Fenster.
fn savgol_weights(window: usize, order: usize, at: f64) -> Vec<f64> {
    let half = (window / 2) as f64;
    let t = |i: usize| (i as f64 - half) / half;
    let m = order + 1;
    let a = (0..m).map(|r| (0..m).map(|c| (0..window).map(|i| t(i).powi((r + c) as i32)).sum()).collect()).collect();
    let c = solve(a, (0..m).map(|k| at.powi(k as i32)).collect());
    (0..window).map(|i| (0..m).map(|k| c[k] * t(i).powi(k as i32)).sum()).collect()
}

pub fn savgol(y: &[f64], window: usize, order: usize) -> Vec<f64> {
    let n = y.len();
    let mut w = window.max(3) | 1;
    if w > n {
        w = if n % 2 == 1 { n } else { n.saturating_sub(1) };
    }
    if w < 3 {
        return y.to_vec();
    }
    let order = order.clamp(1, 6).min(w - 1);
    let half = w / 2;
    let dot = |k: &[f64], s: &[f64]| k.iter().zip(s).map(|(a, b)| a * b).sum::<f64>();
    let mid = savgol_weights(w, order, 0.0);
    (0..n)
        .map(|i| {
            if i < half {
                dot(&savgol_weights(w, order, (i as f64 - half as f64) / half as f64), &y[..w])
            } else if i + half >= n {
                let at = (i - (n - w)) as f64 - half as f64;
                dot(&savgol_weights(w, order, at / half as f64), &y[n - w..])
            } else {
                dot(&mid, &y[i - half..i + half + 1])
            }
        })
        .collect()
}

/// Filterabschnitt 2. Ordnung (a0 = 1).
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
}

/// Butterworth als Kette von Abschnitten. Die Grenzfrequenz ist so korrigiert, dass sie
/// auch nach Vor- und Rückwärtslauf bei −3 dB liegt.
pub fn butter(hz: f64, rate: f64, order: usize, high: bool) -> Result<Vec<Biquad>, String> {
    if !(rate.is_finite() && rate > 0.0) {
        return Err("Abtastrate unbekannt – bitte angeben".into());
    }
    if !(hz > 0.0 && hz < rate / 2.0) {
        return Err(format!("Grenzfrequenz muss zwischen 0 und {:.4} liegen (halbe Abtastrate)", rate / 2.0));
    }
    let n = order.clamp(1, 8);
    let corr = (2f64.sqrt() - 1.0).powf(1.0 / (2 * n) as f64);
    let k = (PI * hz / rate).tan();
    let k = if high { k * corr } else { k / corr };
    let mut out = vec![];
    for i in 0..n / 2 {
        let q = 1.0 / (2.0 * (PI * (2 * i + 1) as f64 / (2 * n) as f64).sin());
        let d = 1.0 + k / q + k * k;
        let b = if high { [1.0 / d, -2.0 / d, 1.0 / d] } else { [k * k / d, 2.0 * k * k / d, k * k / d] };
        out.push(Biquad { b, a: [2.0 * (k * k - 1.0) / d, (1.0 - k / q + k * k) / d] });
    }
    if n % 2 == 1 {
        let d = 1.0 + k;
        let b = if high { [1.0 / d, -1.0 / d, 0.0] } else { [k / d, k / d, 0.0] };
        out.push(Biquad { b, a: [(k - 1.0) / d, 0.0] });
    }
    Ok(out)
}

/// Butterworth-Bandsperre, ebenfalls mit −3 dB an den Grenzen nach Vor- und Rückwärtslauf.
fn bandstop(lo: f64, hi: f64, rate: f64, order: usize) -> Result<Vec<Biquad>, String> {
    butter(lo, rate, 1, false)?; // prüft die Grenzen
    butter(hi, rate, 1, false)?;
    let n = order.clamp(1, 8);
    let (a, b) = ((PI * lo / rate).tan(), (PI * hi / rate).tan());
    let (w2, width) = (a * b, (b - a) * (2f64.sqrt() - 1.0).powf(1.0 / (2 * n) as f64));
    // Nenner s² + c1·s + c0, Nullstellen bei der Mittenfrequenz
    let section = |c1: f64, c0: f64| {
        let d = 1.0 + c1 + c0;
        let (p, q) = ((1.0 + w2) / d, 2.0 * (w2 - 1.0) / d);
        Biquad { b: [p, q, p], a: [2.0 * (c0 - 1.0) / d, (1.0 - c1 + c0) / d] }
    };
    let mut out = vec![];
    for k in 0..n / 2 {
        let pole = Complex64::from_polar(1.0, PI / 2.0 + PI * (2 * k + 1) as f64 / (2 * n) as f64);
        let m = width / pole / 2.0;
        let root = (m * m - w2).sqrt();
        out.extend([m + root, m - root].map(|r| section(-2.0 * r.re, r.norm_sqr())));
    }
    if n % 2 == 1 {
        out.push(section(width, w2));
    }
    Ok(out)
}

fn run(y: &mut [f64], f: &Biquad) {
    // Eingeschwungener Zustand für den ersten Wert vermeidet Einschaltsprünge.
    let x0 = y[0];
    let g = f.b.iter().sum::<f64>() / (1.0 + f.a[0] + f.a[1]);
    let y0 = g * x0;
    let mut s2 = f.b[2] * x0 - f.a[1] * y0;
    let mut s1 = f.b[1] * x0 - f.a[0] * y0 + s2;
    for v in y {
        let x = *v;
        let o = f.b[0] * x + s1;
        s1 = f.b[1] * x - f.a[0] * o + s2;
        s2 = f.b[2] * x - f.a[1] * o;
        *v = o;
    }
}

/// Vorwärts und rückwärts filtern, Ränder punktsymmetrisch fortgesetzt.
pub fn filtfilt(y: &mut [f64], sos: &[Biquad]) {
    let n = y.len();
    if n < 2 {
        return;
    }
    // Randlänge nach dem langsamsten Pol, damit tiefe Grenzfrequenzen einschwingen.
    let slow = sos.iter().map(|f| f.a[1].abs().sqrt().max(if f.a[1] == 0.0 { f.a[0].abs() } else { 0.0 }));
    let r = slow.fold(0.0, f64::max).min(0.999_999_9);
    let pad = if r > 0.0 { (-7.0 / r.ln()).ceil() as usize } else { 0 }.clamp(12, 1_000_000).min(n - 1);
    let (a, b) = (y[0], y[n - 1]);
    let mut e = Vec::with_capacity(n + 2 * pad);
    e.extend((1..=pad).rev().map(|i| 2.0 * a - y[i]));
    e.extend_from_slice(y);
    e.extend((1..=pad).map(|i| 2.0 * b - y[n - 1 - i]));
    for _ in 0..2 {
        for f in sos {
            run(&mut e, f);
        }
        e.reverse();
    }
    y.copy_from_slice(&e[pad..pad + n]);
}

fn line_fit(x: &[f64], y: &[f64]) -> (f64, f64) {
    let ok = || x.iter().zip(y).filter(|(x, y)| x.is_finite() && y.is_finite());
    let n = ok().count().max(1) as f64;
    let (mx, my) = ok().fold((0.0, 0.0), |a, (x, y)| (a.0 + x / n, a.1 + y / n));
    let (xx, xy) = ok().fold((0.0, 0.0), |a, (x, y)| (a.0 + (x - mx).powi(2), a.1 + (x - mx) * (y - my)));
    let b = if xx > 0.0 { xy / xx } else { 0.0 };
    (my - b * mx, b)
}

fn derivative(x: &[f64], y: &[f64]) -> Vec<f64> {
    let n = y.len();
    (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(1), (i + 1).min(n - 1));
            let d = x[b] - x[a];
            if d != 0.0 { (y[b] - y[a]) / d } else { f64::NAN }
        })
        .collect()
}

fn interp(x: &[f64], y: &[f64], at: f64) -> f64 {
    let i = x.partition_point(|&v| v < at);
    if i == 0 || i >= x.len() {
        return if i < x.len() && x[i] == at { y[i] } else { f64::NAN };
    }
    let t = (at - x[i - 1]) / (x[i] - x[i - 1]);
    y[i - 1] + (y[i] - y[i - 1]) * t
}

/// Verschiebung in X, mit der Kurve `b` am besten auf `a` liegt (normierte Kreuzkorrelation).
pub fn align_x(ax: &[f64], ay: &[f64], bx: &[f64], by: &[f64]) -> Option<f64> {
    let clean = |x: &[f64], y: &[f64]| -> (Vec<f64>, Vec<f64>) {
        x.iter().zip(y).filter(|(x, y)| x.is_finite() && y.is_finite()).map(|(x, y)| (*x, *y)).unzip()
    };
    let ((ax, ay), (bx, by)) = (clean(ax, ay), clean(bx, by));
    let sorted = |x: &[f64]| x.len() > 3 && x.windows(2).all(|w| w[0] <= w[1]) && x[0] < x[x.len() - 1];
    if !sorted(&ax) || !sorted(&bx) {
        return None;
    }
    let (la, lb) = (ax[ax.len() - 1] - ax[0], bx[bx.len() - 1] - bx[0]);
    const N: usize = 1 << 16;
    let dt = (la.max(lb) / (N - 1) as f64).max((la / ax.len() as f64).min(lb / bx.len() as f64));
    let grid = |x: &[f64], y: &[f64], len: f64| -> Vec<f64> {
        let n = ((len / dt) as usize + 1).min(N);
        let mut v: Vec<f64> = (0..n).map(|i| interp(x, y, x[0] + i as f64 * dt)).collect();
        fill_gaps(&mut v);
        let m = v.iter().sum::<f64>() / n as f64;
        v.iter_mut().for_each(|v| *v -= m);
        v
    };
    let (a, b) = (grid(&ax, &ay, la), grid(&bx, &by, lb));
    let size = (a.len() + b.len()).next_power_of_two();
    let mut plan = FftPlanner::new();
    let fwd = plan.plan_fft_forward(size);
    let spec = |v: &[f64]| {
        let mut c: Vec<Complex64> = v.iter().map(|&r| Complex64::new(r, 0.0)).collect();
        c.resize(size, Complex64::default());
        fwd.process(&mut c);
        c
    };
    let (fa, fb) = (spec(&a), spec(&b));
    let mut c: Vec<Complex64> = fa.iter().zip(&fb).map(|(a, b)| a * b.conj()).collect();
    plan.plan_fft_inverse(size).process(&mut c);
    // Korrelationskoeffizient im Überlappungsbereich (mindestens 20 % Überlappung).
    // Die Mindestvarianz verhindert, dass flache Kurvenenden als perfekte Treffer gelten.
    let sums = |v: &[f64]| {
        let mut s = vec![(0.0, 0.0)];
        v.iter().for_each(|x| s.push((s.last().unwrap().0 + x, s.last().unwrap().1 + x * x)));
        s
    };
    let (sa, sb) = (sums(&a), sums(&b));
    let (na, nb) = (a.len() as i64, b.len() as i64);
    let min_overlap = (na.min(nb) / 5).max(3);
    let score = |lag: i64| {
        let (s, e) = (lag.max(0), na.min(nb + lag));
        if e - s < min_overlap {
            return f64::NEG_INFINITY;
        }
        let n = (e - s) as f64;
        let part = |t: &[(f64, f64)], s: i64, e: i64| {
            let (p, q) = (t[s as usize], t[e as usize]);
            let sum = q.0 - p.0;
            (sum, (q.1 - p.1 - sum * sum / n).max(0.25 * t[t.len() - 1].1).max(1e-300))
        };
        let ((ma, va), (mb, vb)) = (part(&sa, s, e), part(&sb, s - lag, e - lag));
        let ab = c[lag.rem_euclid(size as i64) as usize].re / size as f64;
        (ab - ma * mb / n) / (va * vb).sqrt()
    };
    let best = (-(nb - 1)..na).max_by(|&p, &q| score(p).total_cmp(&score(q)))?;
    if !score(best).is_finite() {
        return None;
    }
    // Scheitel einer Parabel für Genauigkeit unterhalb des Rasters
    let (l, m, r) = (score(best - 1), score(best), score(best + 1));
    let den = l - 2.0 * m + r;
    let sub = if l.is_finite() && r.is_finite() && den < 0.0 { (0.5 * (l - r) / den).clamp(-0.5, 0.5) } else { 0.0 };
    Some(ax[0] - bx[0] + (best as f64 + sub) * dt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xs(n: usize, rate: f64) -> Vec<f64> {
        (0..n).map(|i| i as f64 / rate).collect()
    }
    fn sine(x: &[f64], f: f64) -> Vec<f64> {
        x.iter().map(|x| (2.0 * PI * f * x).sin()).collect()
    }
    fn rms(y: &[f64]) -> f64 {
        (y.iter().map(|v| v * v).sum::<f64>() / y.len() as f64).sqrt()
    }
    fn gain(f: f64, step: &Step) -> f64 {
        let x = xs(20_000, 1000.0);
        let mut y = sine(&x, f);
        let r0 = rms(&y[5000..15000]);
        apply(&x, &mut y, std::slice::from_ref(step), sample_rate(&x).unwrap()).unwrap();
        rms(&y[5000..15000]) / r0
    }

    #[test]
    fn butterworth() {
        for order in 1..=8 {
            let lp = Step::Lowpass { hz: 50.0, order };
            let hp = Step::Highpass { hz: 50.0, order };
            assert!((gain(50.0, &lp) - 0.5f64.sqrt()).abs() < 0.01, "TP {order}: {}", gain(50.0, &lp));
            assert!((gain(50.0, &hp) - 0.5f64.sqrt()).abs() < 0.01, "HP {order}: {}", gain(50.0, &hp));
            assert!(gain(1.0, &lp) > 0.99 && gain(1.0, &hp) < 0.01);
            assert!(gain(450.0, &hp) > 0.99 && gain(450.0, &lp) < 0.01);
        }
        assert!(butter(600.0, 1000.0, 2, false).is_err());
        assert!(butter(1.0, f64::NAN, 2, false).is_err());
    }

    #[test]
    fn sperre_spektrum_und_ausreisser() {
        let stop = Step::Bandstop { lo: 40.0, hi: 60.0, order: 4 };
        assert!(gain(49.0, &stop) < 0.01 && gain(5.0, &stop) > 0.99 && gain(300.0, &stop) > 0.99, "{}", gain(49.0, &stop));
        for order in 1..=8 {
            let s = Step::Bandstop { lo: 40.0, hi: 60.0, order };
            assert!((gain(40.0, &s) - 0.5f64.sqrt()).abs() < 0.01 && (gain(60.0, &s) - 0.5f64.sqrt()).abs() < 0.01, "{order}");
        }
        let x = xs(10_000, 1000.0);
        let y: Vec<f64> = sine(&x, 50.0).iter().zip(sine(&x, 120.0)).map(|(a, b)| 3.0 * a + b + 7.0).collect();
        let Spectrum { freq: f, amp: a, .. } = spectrum(&[], &y, 1000.0, &SpecOpts::default(), &Progress::default()).unwrap();
        let at = |hz: f64| a[f.iter().position(|v| (v - hz).abs() < 1e-9).unwrap()];
        assert!((at(50.0) - 3.0).abs() < 0.01 && (at(120.0) - 1.0).abs() < 0.01 && at(200.0) < 0.001);
        let mut y: Vec<f64> = (0..100).map(|i| (i as f64 * 0.1).sin()).collect();
        let clean = y.clone();
        y[40] = 99.0;
        apply(&x[..100], &mut y, &[Step::Hampel { window: 11, sigma: 4.0 }], 1.0).unwrap();
        assert!(y.iter().zip(&clean).all(|(a, b)| (a - b).abs() < 0.2));
        assert_eq!(Step::GROUPS.iter().map(|g| g.1).sum::<usize>(), Step::ALL.len());
    }

    #[test]
    fn spektrum_einstellen() {
        let rate = 1000.0;
        let x: Vec<f64> = (0..8000).map(|i| 100.0 + i as f64 / rate).collect();
        let y: Vec<f64> = x.iter().map(|x| 3.0 * (2.0 * PI * 50.0 * x).sin() + 0.03 * (2.0 * PI * 200.0 * x).cos() + 7.0 + 2.0 * (x - 100.0)).collect();
        let go = |o: SpecOpts| spectrum(&x, &y, rate, &o, &Progress::default()).unwrap();
        let basic = || SpecOpts { segment: 1000, detrend: Detrend::Line, ..Default::default() };
        for (w, ..) in Window::ALL {
            let s = go(SpecOpts { window: w, ..basic() });
            assert_eq!((s.n, s.parts, s.peaks[0][0]), (1000, 15, 50.0), "{w:?}");
            assert!((s.peaks[0][1] - 3.0).abs() < 0.01, "{w:?}: {:?}", s.peaks);
            assert!(s.uneven < 1e-9);
        }
        let s = go(SpecOpts { scale: Scale::Rms, overlap: 0.0, ..basic() });
        assert!((s.peaks[0][1] - 3.0 / 2f64.sqrt()).abs() < 0.01 && s.parts == 8);
        // Die Fläche unter der Leistungsdichte ist die mittlere Leistung.
        let s = go(SpecOpts { scale: Scale::Density, ..basic() });
        assert!((s.amp.iter().sum::<f64>() * 1.0 - 4.5).abs() < 0.02, "{}", s.amp.iter().sum::<f64>());
        let s = go(SpecOpts { decibel: true, ..basic() });
        assert!((s.peaks[0][1] - 20.0 * 3f64.log10()).abs() < 0.05 && s.amp.iter().all(|v| v.is_finite()));
        let s = go(SpecOpts { band: Some([300.0, 100.0]), ..basic() });
        assert_eq!((s.freq[0], *s.freq.last().unwrap(), s.peaks[0][0]), (100.0, 300.0, 200.0));
        let s = go(SpecOpts { part: Some([1.0, 2.0]), segment: 0, log: true, ..basic() });
        assert!((1000..=1001).contains(&s.n) && s.freq[0] > 0.0);
        // Ohne Abzug steht der Gleichanteil bei 0 Hz.
        let flat = vec![7.0; 1000];
        let o = SpecOpts { detrend: Detrend::None, ..Default::default() };
        assert!((spectrum(&[], &flat, rate, &o, &Progress::default()).unwrap().amp[0] - 7.0).abs() < 1e-9);
        assert!(spectrum(&x, &y, f64::NAN, &o, &Progress::default()).is_err());
        assert!(spectrum(&x, &y, rate, &SpecOpts { band: Some([800.0, 900.0]), ..o }, &Progress::default()).is_err());
        let wild: Vec<f64> = (0..1000).map(|i| i as f64 + if i % 2 == 0 { 0.4 } else { 0.0 }).collect();
        assert!(spectrum(&wild, &y[..1000], 1.0, &SpecOpts::default(), &Progress::default()).unwrap().uneven > 0.4);
    }

    #[test]
    fn luecken_verbinden() {
        let n = f64::NAN;
        let x: Vec<f64> = (0..10).map(|i| i as f64).collect();
        let mut y = vec![n, 1.0, n, n, 4.0, n, n, n, 8.0, n];
        apply(&x, &mut y, &[Step::Connect(2)], 1.0).unwrap();
        assert_eq!(format!("{y:?}"), "[NaN, 1.0, 2.0, 3.0, 4.0, NaN, NaN, NaN, 8.0, NaN]");
        apply(&x, &mut y, &[Step::Connect(3), Step::Scale { factor: 2.0, offset: 0.0 }], 1.0).unwrap();
        assert_eq!(format!("{y:?}"), "[NaN, 2.0, 4.0, 6.0, 8.0, 10.0, 12.0, 14.0, 16.0, NaN]");
    }

    #[test]
    fn nullphasig_und_gleichanteil() {
        let x = xs(4000, 1000.0);
        let mut y: Vec<f64> = sine(&x, 5.0).iter().map(|v| v + 100.0).collect();
        let org = y.clone();
        apply(&x, &mut y, &[Step::Lowpass { hz: 100.0, order: 4 }], 1000.0).unwrap();
        let err = y.iter().zip(&org).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        assert!(err < 0.02, "{err}");
        apply(&x, &mut y, &[Step::Highpass { hz: 0.05, order: 2 }], 1000.0).unwrap();
        assert!(y[2000].abs() < 2.0, "Gleichanteil entfernt: {}", y[2000]);
    }

    #[test]
    fn glaetten() {
        let y: Vec<f64> = (0..101).map(|i| 2.0 + 0.5 * i as f64).collect();
        for s in [moving_avg(&y, 11), median(&y, 11), savgol(&y, 11, 2)] {
            assert!(s.iter().zip(&y).all(|(a, b)| (a - b).abs() < 1e-9), "Gerade bleibt Gerade");
        }
        let cubic: Vec<f64> = (0..60).map(|i| (i as f64 / 10.0).powi(3)).collect();
        let s = savgol(&cubic, 15, 3);
        assert!(s.iter().zip(&cubic).all(|(a, b)| (a - b).abs() < 1e-6));
        let mut spike = vec![1.0; 50];
        spike[20] = 1000.0;
        assert_eq!(median(&spike, 3), vec![1.0; 50]);
        assert_eq!(savgol(&[1.0, 2.0], 9, 3), [1.0, 2.0]);
    }

    #[test]
    fn nullabgleich_aus_rahmen_und_punkten() {
        let x = xs(8, 1.0);
        let y = [1.0, 2.0, 90.0, f64::NAN, 3.0, 10.0, 20.0, 30.0];
        let frame = Area::frame([4.5, 50.0], [-1.0, 0.0]);
        // Der Ausreißer liegt über dem Rahmen, die Lücke zählt nicht.
        assert_eq!(picked(&x, &y, &[frame]), Some((3, 2.0)));
        // Ein Punkt trifft den nächsten Messwert; doppelt Gewähltes zählt einmal.
        assert_eq!(picked(&x, &y, &[Area { x: [5.2, 5.2], y: None }]), Some((1, 10.0)));
        assert_eq!(picked(&x, &y, &[frame, frame, Area::point(4.0, 3.0), Area::point(5.0, 10.0)]), Some((4, 4.0)));
        assert_eq!(picked(&x, &y, &[Area::point(99.0, 1.0)]), None);
        // Bei gleichem X entscheidet die Höhe, z. B. auf Hin- und Rückweg.
        assert_eq!(picked(&[1.0, 2.0, 1.0], &[5.0, 6.0, 9.0], &[Area::point(1.0, 8.5)]), Some((1, 9.0)));
        let mut z = y.to_vec();
        apply(&x, &mut z, &[Step::Zero(ZeroRef::Areas(vec![frame]))], 1.0).unwrap();
        assert_eq!((z[0], z[7]), (-1.0, 28.0));
        let mut same = y[4..].to_vec();
        apply(&x[4..], &mut same, &[Step::Zero(ZeroRef::Areas(vec![]))], 1.0).unwrap();
        assert_eq!(same, y[4..]);
    }

    #[test]
    fn nullabgleich_und_luecken() {
        let areas = |a| Step::Zero(ZeroRef::Areas(a));
        let x = xs(6, 1.0);
        let mut y = vec![5.0, 7.0, f64::NAN, 11.0, 13.0, 15.0];
        apply(&x, &mut y, &[Step::Zero(ZeroRef::FirstN(2))], 1.0).unwrap();
        assert_eq!((y[0], y[1], y[3]), (-1.0, 1.0, 5.0));
        assert!(y[2].is_nan());
        apply(&x, &mut y, &[areas(vec![Area { x: [5.0, 4.0], y: None }])], 1.0).unwrap();
        assert_eq!(y[4] + y[5], 0.0);
        assert!(apply(&x, &mut y, &[areas(vec![Area { x: [50.0, 60.0], y: None }])], 1.0).is_err());
        apply(&x, &mut y, &[Step::Detrend], 1.0).unwrap();
        assert!(y.iter().filter(|v| v.is_finite()).all(|v| v.abs() < 1e-9));
        let mut all_nan = vec![f64::NAN; 6];
        apply(&x, &mut all_nan, &[Step::MovingAvg(3)], 1.0).unwrap();
    }

    #[test]
    fn ableitung_und_integral() {
        let x = xs(100, 10.0);
        let mut y: Vec<f64> = x.iter().map(|x| 3.0 * x + 1.0).collect();
        apply(&x, &mut y, &[Step::Derivative], 10.0).unwrap();
        assert!(y.iter().all(|v| (v - 3.0).abs() < 1e-9));
        apply(&x, &mut y, &[Step::Integral], 10.0).unwrap();
        assert!((y[99] - 3.0 * x[99]).abs() < 1e-9);
    }

    #[test]
    fn ausrichten() {
        let f = |t: f64| (-(t - 4.0).powi(2)).exp() * 5.0 + (-(t - 7.0).powi(2) * 4.0).exp() * 2.0;
        let ax = xs(1000, 100.0);
        let ay: Vec<f64> = ax.iter().map(|&t| f(t)).collect();
        let bx: Vec<f64> = (0..700).map(|i| 50.0 + i as f64 * 0.013).collect();
        let by: Vec<f64> = bx.iter().map(|&t| f(t - 48.765) + 3.0).collect();
        let dx = align_x(&ax, &ay, &bx, &by).unwrap();
        assert!((dx + 48.765).abs() < 0.01, "{dx}");
    }
}
