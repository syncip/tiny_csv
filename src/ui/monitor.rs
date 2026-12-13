//! Auslastung von PC und Programm für die Fußzeile.

use super::{app::thousands, kit};
use crate::core::view::Data;
use eframe::egui::{RichText, Ui};
use parking_lot::Mutex;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use sysinfo::{DiskRefreshKind, Disks, ProcessRefreshKind, ProcessesToUpdate, System};

/// Messwerte der letzten Sekunde
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Sample {
    /// Prozessorlast des ganzen PCs und dieses Programms, 0 bis 100
    pub cpu: f32,
    pub own: f32,
    pub ram_used: u64,
    pub ram_total: u64,
    /// Arbeitsspeicher, den das Programm selbst belegt, ohne eingeblendete Dateien
    pub own_ram: u64,
    /// Bytes je Sekunde, die alle Datenträger zusammen lesen
    pub disk: f64,
    /// Anteil der gezeigten Datei, der gerade im Arbeitsspeicher des Programms liegt
    pub file: Option<f32>,
}

#[derive(Default)]
struct Shared {
    sample: Mutex<Option<Sample>>,
    data: Mutex<Weak<Data>>,
}

/// Misst auf einem eigenen Thread, damit die Oberfläche nie darauf wartet.
#[derive(Default)]
pub struct Monitor {
    shared: Arc<Shared>,
    running: bool,
    /// Langsamstes Bild der letzten Sekunde: Rechenzeit und wann es war
    slow: Option<(f32, Instant)>,
}

impl Monitor {
    /// Meldet die gezeigte Datei und die Rechenzeit des letzten Bildes.
    pub fn watch(&mut self, data: Option<&Arc<Data>>, frame: Option<f32>) {
        *self.shared.data.lock() = data.map_or(Weak::new(), Arc::downgrade);
        if let Some(f) = frame {
            if self.slow.is_none_or(|(s, t)| f >= s || t.elapsed() > Duration::from_secs(1)) {
                self.slow = Some((f, Instant::now()));
            }
        }
        if !std::mem::replace(&mut self.running, true) {
            let shared = Arc::downgrade(&self.shared);
            std::thread::spawn(move || run(&shared));
        }
    }

    pub fn sample(&self) -> Option<Sample> {
        *self.shared.sample.lock()
    }

    fn frame_ms(&self) -> f32 {
        self.slow.map_or(0.0, |s| s.0 * 1000.0)
    }

    /// Kurzfassung für die Fußzeile
    pub fn text(&self, room: f32) -> Option<String> {
        let s = self.sample()?;
        let ram = 100.0 * s.ram_used as f32 / s.ram_total.max(1) as f32;
        let mut t = format!("CPU {:.0} %", s.cpu);
        if room > 330.0 {
            t += &format!(" (davon tiny_csv {:.0} %)", s.own);
        }
        t += &format!("  ·  RAM {ram:.0} %");
        if let Some(f) = s.file.filter(|_| room > 220.0) {
            t += &format!("  ·  Datei {} im RAM", percent(f));
        }
        Some(t)
    }

    pub fn ui(&self, ui: &mut Ui, size: Option<u64>, busy: Option<&str>) {
        ui.set_width(350.0);
        let Some(s) = self.sample() else {
            ui.label("Wird gemessen …");
            return;
        };
        ui.label(RichText::new(verdict(&s, self.frame_ms(), busy)).font(kit::bold(13.0)));
        ui.separator();
        kit::value(ui, "Prozessor, ganzer PC", &format!("{:.0} %", s.cpu));
        kit::value(ui, "Prozessor, tiny_csv", &format!("{:.0} %", s.own));
        kit::value(ui, "Arbeitsspeicher, ganzer PC", &format!("{} von {}", gb(s.ram_used), gb(s.ram_total)));
        kit::value(ui, "Arbeitsspeicher, tiny_csv", &gb(s.own_ram));
        kit::value(ui, "Datenträger lesen", &format!("{} MB/s", thousands((s.disk / 1e6).round() as u64)));
        if let (Some(f), Some(n)) = (s.file, size) {
            kit::value(ui, "Datei im RAM", &format!("{} ({} von {})", percent(f), gb((n as f64 * f as f64) as u64), gb(n)));
        }
        kit::value(ui, "Langsamstes Bild", &format!("{:.0} ms", self.frame_ms()));
        ui.separator();
        kit::note(
            ui,
            "Große Dateien liest tiny_csv nur dort, wo Werte gebraucht werden. Was im RAM liegt, steht sofort bereit. \
             Windows gibt diesen Platz frei, sobald ein anderes Programm ihn braucht.",
        );
    }
}

fn gb(b: u64) -> String {
    let v = b as f64 / f64::from(1 << 30);
    if v * 1024.0 < 10.0 {
        format!("{:.1} MB", v * 1024.0).replace('.', ",")
    } else if v < 1.0 {
        format!("{:.0} MB", v * 1024.0)
    } else {
        format!("{v:.1} GB").replace('.', ",")
    }
}

fn percent(f: f32) -> String {
    match f * 100.0 {
        p if p > 0.0 && p < 1.0 => "unter 1 %".into(),
        p => format!("{:.0} %", p.floor()),
    }
}

/// Der wahrscheinlichste Grund, warum es gerade schnell oder langsam geht
fn verdict(s: &Sample, frame_ms: f32, busy: Option<&str>) -> String {
    let free = s.ram_total.saturating_sub(s.ram_used);
    if s.ram_total > 0 && free < s.ram_total / 20 {
        return format!("Der Arbeitsspeicher ist fast voll, nur noch {} sind frei. Das bremst alle Programme.", gb(free));
    }
    if let Some(b) = busy {
        if s.disk > 50e6 && s.own < 50.0 {
            return format!("{b}. Das Tempo bestimmt gerade der Datenträger mit {:.0} MB/s.", s.disk / 1e6);
        }
        return format!("{b}. Esc bricht ab.");
    }
    if s.cpu - s.own > 60.0 {
        return format!("Andere Programme belasten den Prozessor mit {:.0} %.", s.cpu - s.own);
    }
    if frame_ms > 50.0 {
        return format!("Das Zeichnen dauert {frame_ms:.0} ms je Bild. Ein kleinerer Ausschnitt oder weniger Kurven helfen.");
    }
    "Alles frei, nichts bremst.".into()
}

fn run(shared: &Weak<Shared>) {
    let Ok(mut sys) = System::new() else { return };
    let disk_kind = DiskRefreshKind::nothing().with_io_usage();
    let mut disks = Disks::new_with_refreshed_list_specifics(disk_kind).ok();
    let pid = sysinfo::get_current_pid().ok();
    let kind = ProcessRefreshKind::nothing().with_cpu().with_memory();
    let mut last = Instant::now();
    // Die erste Messung hat noch keinen Vergleichswert und wird verworfen.
    for round in 0u64.. {
        if round > 0 {
            std::thread::sleep(Duration::from_millis(if round == 1 { 300 } else { 1000 }));
        }
        let Some(shared) = shared.upgrade() else { return };
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        if let Some(p) = pid {
            sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[p]), false, kind);
        }
        let dt = last.elapsed().as_secs_f64().max(1e-3);
        last = Instant::now();
        let disk = disks.as_mut().map_or(0.0, |d| {
            d.refresh_specifics(false, disk_kind);
            d.iter().map(|d| d.usage().read_bytes as f64).sum::<f64>() / dt
        });
        if round == 0 {
            continue;
        }
        let own = pid.and_then(|p| sys.process(p));
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f32;
        let data = shared.data.lock().upgrade();
        let sample = Sample {
            cpu: sys.global_cpu_usage(),
            own: own.map_or(0.0, |p| p.cpu_usage() / cores).min(100.0),
            ram_used: sys.total_memory().saturating_sub(sys.available_memory()),
            ram_total: sys.total_memory(),
            own_ram: own.map_or(0, |p| p.virtual_memory()),
            disk,
            file: data.as_deref().map(|d| match d {
                Data::Owned(_) => 1.0,
                Data::Map(m) | Data::Temp(m, _) => resident(m),
            }),
        };
        *shared.sample.lock() = Some(sample);
    }
}

/// Anteil der Seiten im Arbeitsspeicher, geschätzt an gleichmäßig verteilten Stellen. Die Abfrage lädt selbst nichts nach.
#[cfg(windows)]
fn resident(m: &[u8]) -> f32 {
    use std::ffi::c_void;
    #[repr(C)]
    struct Page {
        at: *const c_void,
        flags: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32QueryWorkingSetEx(process: *mut c_void, list: *mut Page, bytes: u32) -> i32;
    }
    const PAGE: usize = 4096;
    let n = m.len().div_ceil(PAGE).min(4096);
    if n == 0 {
        return 1.0;
    }
    let step = m.len() / n;
    let mut list: Vec<Page> = (0..n).map(|i| Page { at: m[i * step..].as_ptr().cast(), flags: 0 }).collect();
    // SAFETY: Alle Adressen liegen in `m`; die Liste hat die angegebene Größe und wird nur hier beschrieben.
    let ok = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), list.as_mut_ptr(), (n * size_of::<Page>()) as u32) };
    if ok == 0 { 0.0 } else { list.iter().filter(|p| p.flags & 1 == 1).count() as f32 / n as f32 }
}

#[cfg(not(windows))]
fn resident(_: &[u8]) -> f32 {
    1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nennt_den_wahrscheinlichen_grund() {
        let s = Sample { cpu: 10.0, own: 5.0, ram_used: 8 << 30, ram_total: 16 << 30, ..Default::default() };
        assert!(verdict(&s, 5.0, None).starts_with("Alles frei"));
        assert!(verdict(&s, 80.0, None).contains("Zeichnen"));
        assert!(verdict(&Sample { cpu: 90.0, ..s }, 5.0, None).contains("Andere Programme"));
        assert!(verdict(&Sample { disk: 2e9, ..s }, 5.0, Some("Suche läuft")).contains("2000 MB/s"));
        assert!(verdict(&Sample { own: 90.0, cpu: 95.0, ..s }, 5.0, Some("Suche läuft")).contains("Esc"));
        assert!(verdict(&Sample { ram_used: 16 << 30, ..s }, 5.0, None).contains("fast voll"));
    }

    #[test]
    fn misst_pc_und_datei() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), vec![b'1'; 8 << 20]).unwrap();
        // SAFETY: Die Datei gehört dem Test und ändert sich nicht.
        let map = unsafe { memmap2::Mmap::map(&std::fs::File::open(file.path()).unwrap()).unwrap() };
        assert!(resident(&map) < 0.5);
        let half: u64 = map[..4 << 20].iter().step_by(512).map(|b| u64::from(*b)).sum();
        assert!(half > 0);
        assert!((0.4..0.9).contains(&resident(&map)), "{}", resident(&map));
        let mut m = Monitor::default();
        let data = Arc::new(Data::Map(map));
        m.watch(Some(&data), Some(0.01));
        let t = Instant::now();
        while m.sample().is_none() && t.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let s = m.sample().expect("keine Messung");
        assert!(s.ram_total > 1 << 30 && s.ram_used > 0 && s.own_ram > 0 && s.file.is_some(), "{s:?}");
        assert!((0.0..=100.0).contains(&s.cpu) && (0.0..=100.0).contains(&s.own));
    }
}
